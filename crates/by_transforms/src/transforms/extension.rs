//! Lowering for `extension` declarations and their call sites.
//!
//! An `extension list:` block parses to a `ClassDef` carrying a synthetic
//! `extension_def` marker. Python has no extension methods and builtin C types
//! cannot be monkey-patched, so extensions are resolved entirely at transpile
//! time:
//!
//! - each member lowers to a module-level backing function
//!   (`def second(self)` inside `extension list:` → `def
//!   _by_ext__list__second(self)`), tagged with a `# basedpython: extension
//!   <kind> <header>` marker comment carrying the member kind and the original
//!   header (including any bracket bounds) for the reverse transform
//! - call sites are rewritten by type: ty resolves `xs.second()` to the
//!   extension member, and the call lowers to `_by_ext__list__second(xs)`.
//!   a computed property drops the parentheses (`name.shouty` →
//!   `_by_ext__str__shouty(name)`); an unapplied method reference becomes a
//!   `functools.partial`
//! - when the extension lives in another module, the precise import of the
//!   backing function is emitted (`from textwrap import
//!   _by_ext__str__dedented`), so `import textwrap` on the surface carries
//!   the extensions with no runtime cost
//!
//! backing functions are plain and unannotated: their annotations reference
//! the extended type's type parameters (`Element` on `list`), which have no
//! runtime binding at module level. member bodies, decorators and the arguments
//! and callees of calls pass through as source, so what other passes lower inside
//! them, or add to them, still composes. a member that reads its own type
//! parameters keeps them, for the wrapper that gives it their values. when a
//! module declares more than one extension of the same target, later ones
//! mangle with an ordinal (`_by_ext2__list__…`) so their members don't
//! collide — the same rule ty uses when resolving call sites

use std::collections::{BTreeSet, HashMap};

use ruff_python_ast::helpers::{MemberVisibility, is_optional_chain_link, property_backing_name};
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{self as ast, Expr, PySourceType, Stmt};
use ruff_python_parser::parse_unchecked_source;
use ruff_text_size::{Ranged, TextRange};
use ty_python_semantic::ExtensionMemberKind;

use super::ast_driver::{Fragment, PassContext, TypeAwarePass};
use super::checker_markers::decorator_lines;
use super::implicit_receiver::unqualified_extension_method;
use super::operand::Operand;
use super::properties::AccessorBodies;
use super::reified_generic::keeps_type_parameters;
use super::repeated_underscore::{WrittenNames, positional_only_count};
use super::source_util::{
    definition_keyword, is_synthetic_decorator, line_indent, line_start,
    needs_parentheses_as_argument,
};
use crate::Config;
use crate::functions::FunctionRecord;
use crate::type_info::TypeInfo;

/// the marker-comment prefix that ties a backing function to its extension
pub(crate) const EXTENSION_MARKER: &str = "# basedpython: extension";

/// the mangled module-level name of an extension member's backing function.
/// `ordinal` is the extension's occurrence index among same-target extensions
/// in its module — mirrored by ty's `backing_function_name`.
///
/// exactly one leading underscore: python private-name-mangles any `__name`
/// reference inside a class body, so a two-underscore name would break an
/// extension call written in one
fn backing_name(target: &str, ordinal: usize, member: &str) -> String {
    if ordinal == 0 {
        format!("_by_ext__{target}__{member}")
    } else {
        format!("_by_ext{}__{target}__{member}", ordinal + 1)
    }
}

/// one line of whatever came in: runs of whitespace (including newlines) become
/// a single space, and none is left against a bracket or a comma. a marker
/// comment has to be one line, and the source it quotes need not be
fn collapse_whitespace(header: &str) -> String {
    let mut out = String::with_capacity(header.len());
    for word in header.split_whitespace() {
        let joins_left = out.ends_with(['(', '[']) || out.is_empty();
        let joins_right = word.starts_with([')', ']', ',']);
        if !joins_left && !joins_right {
            out.push(' ');
        }
        out.push_str(word);
    }
    // a trailing comma before the closing bracket is the formatter's magic
    // trailing comma, not part of the header's meaning
    out.replace(",)", ")").replace(",]", "]")
}

/// the spelled member kind, syntactically: a real `@property` decorator or a
/// synthetic `static` / `classmethod` modifier marker
fn member_kind(func: &ast::StmtFunctionDef, source: &str) -> ExtensionMemberKind {
    for decorator in &func.decorator_list {
        let Expr::Name(name) = &decorator.expression else {
            continue;
        };
        if is_synthetic_decorator(source, decorator) {
            match name.id.as_str() {
                "static" => return ExtensionMemberKind::StaticMethod,
                "classmethod" => return ExtensionMemberKind::ClassMethod,
                // an accessor block writes no `@`, so its getter carries a
                // synthetic marker where a decorated member would say `@property`
                "__property__" => return ExtensionMemberKind::Property,
                "__static_property__" => return ExtensionMemberKind::StaticProperty,
                _ => {}
            }
        } else if name.id.as_str() == "property" {
            return ExtensionMemberKind::Property;
        }
    }
    ExtensionMemberKind::Method
}

fn kind_word(kind: ExtensionMemberKind) -> &'static str {
    match kind {
        ExtensionMemberKind::Method => "method",
        ExtensionMemberKind::Property => "property",
        ExtensionMemberKind::StaticMethod => "static",
        ExtensionMemberKind::ClassMethod => "classmethod",
        ExtensionMemberKind::StaticProperty => "staticproperty",
    }
}

pub(crate) fn parse_kind_word(word: &str) -> Option<ExtensionMemberKind> {
    match word {
        "method" => Some(ExtensionMemberKind::Method),
        "property" => Some(ExtensionMemberKind::Property),
        "static" => Some(ExtensionMemberKind::StaticMethod),
        "classmethod" => Some(ExtensionMemberKind::ClassMethod),
        "staticproperty" => Some(ExtensionMemberKind::StaticProperty),
        _ => None,
    }
}

/// render a member's parameter list without annotations (they reference type
/// parameters with no runtime binding). defaults pass through as source spans
/// so lowerings inside them compose, and so does the end of each parameter, where a
/// lowering writes a default the source leaves out or the `/` it moves there
fn parameter_fragments(
    parameters: &ast::Parameters,
    written: WrittenNames,
    fragments: &mut Vec<Fragment>,
) {
    let mut first = true;
    let mut separate = |fragments: &mut Vec<Fragment>| {
        if !first {
            fragments.push(Fragment::Lit(", ".to_owned()));
        }
        first = false;
    };
    let name =
        |parameter: &ast::Parameter| crate::python_parameter_name(parameters, parameter, written);
    // a repeated `_` moves the `/` to after the last of them, as an insertion at the end of
    // that parameter
    let written_slash = Some(parameters.posonlyargs.len())
        .filter(|&count| count > 0 && count == positional_only_count(parameters, written));
    for (index, param) in parameters
        .posonlyargs
        .iter()
        .chain(&parameters.args)
        .enumerate()
    {
        separate(fragments);
        fragments.push(Fragment::Lit(name(&param.parameter).to_string()));
        push_default(param, fragments);
        if written_slash == Some(index + 1) {
            separate(&mut *fragments);
            fragments.push(Fragment::Lit("/".to_owned()));
        }
    }
    if let Some(vararg) = &parameters.vararg {
        separate(&mut *fragments);
        fragments.push(Fragment::Lit(format!("*{}", name(vararg))));
    } else if !parameters.kwonlyargs.is_empty() {
        separate(&mut *fragments);
        fragments.push(Fragment::Lit("*".to_owned()));
    }
    for param in &parameters.kwonlyargs {
        separate(fragments);
        fragments.push(Fragment::Lit(name(&param.parameter).to_string()));
        push_default(param, fragments);
    }
    if let Some(kwarg) = &parameters.kwarg {
        separate(&mut *fragments);
        fragments.push(Fragment::Lit(format!("**{}", name(kwarg))));
    }
}

/// the default of `parameter`, and its end, where a lowering inserts what follows it
fn push_default(parameter: &ast::ParameterWithDefault, fragments: &mut Vec<Fragment>) {
    if let Some(default) = &parameter.default {
        fragments.push(Fragment::Lit("=".to_owned()));
        fragments.push(Fragment::Src(default.range()));
    }
    // a parenthesized default ends ahead of the parameter
    if parameter
        .default
        .as_ref()
        .is_none_or(|default| default.end() != parameter.end())
    {
        fragments.push(Fragment::Src(TextRange::empty(parameter.end())));
    }
}

/// lowers `extension` blocks to module-level backing functions
pub(crate) struct ExtensionBlockPass<'a> {
    source: &'a str,
    written: WrittenNames<'a>,
    bodies: AccessorBodies<'a>,
    is_stub: bool,
}

impl<'a> ExtensionBlockPass<'a> {
    pub(crate) fn new(
        source: &'a str,
        written: WrittenNames<'a>,
        bodies: AccessorBodies<'a>,
        config: &Config,
    ) -> Self {
        Self {
            source,
            written,
            bodies,
            is_stub: config.is_stub,
        }
    }

    /// lower one extension block to its backing functions, in place. the block
    /// is replaced where it stands so the method bodies keep their original
    /// source ranges — that lets the sibling passes (extension-call rewrite,
    /// coalesce, cast, …) compose their edits inside the `Src` body spans. the
    /// finished `def`s are later hoisted to the module top by
    /// [`hoist_backing_functions`], because a member may be called before the
    /// block's source position
    fn lower_block(
        &self,
        class: &ast::StmtClassDef,
        ordinal: usize,
        types: &dyn TypeInfo,
        ctx: &mut PassContext,
    ) {
        let source = self.source;
        let target = class.name.as_str();
        // the header spelling between `extension ` and `:`, bounds and
        // conformance list included — carried on each backing function so the
        // reverse transform can re-sugar the block faithfully
        let header_end = class
            .arguments
            .as_deref()
            .map(Ranged::end)
            .or_else(|| {
                class
                    .type_params
                    .as_deref()
                    .map(|params| params.range.end())
            })
            .unwrap_or_else(|| class.name.range().end());
        // collapsed to one line: the header goes into a `#` comment, and the
        // formatter wraps a long conformance list across lines all by itself —
        // splicing that in verbatim produced output that would not parse
        let header = collapse_whitespace(
            &source[usize::from(class.name.range().start())..usize::from(header_end)],
        );
        let header = header.as_str();

        let mut fragments: Vec<Fragment> = Vec::new();
        let mut first_member = true;
        for stmt in &class.body {
            let func = match stmt {
                Stmt::FunctionDef(func) => func,
                // a docstring, `...`, or `pass` adds nothing to the lowering
                Stmt::Expr(expr)
                    if matches!(
                        &*expr.value,
                        Expr::StringLiteral(_) | Expr::EllipsisLiteral(_)
                    ) =>
                {
                    continue;
                }
                Stmt::Pass(_) => continue,
                other => {
                    ctx.errors.push(format!(
                        "extension `{target}` may only contain methods and computed \
                        properties (line with offset {})",
                        u32::from(other.range().start()),
                    ));
                    continue;
                }
            };

            if !first_member {
                fragments.push(Fragment::Lit("\n\n".to_owned()));
            }
            first_member = false;

            // the kind every call of the member was resolved as, so the backing function takes
            // the receiver those calls pass it
            let kind = types
                .extension_member_kind(class, func.name.as_str())
                .unwrap_or_else(|| member_kind(func, source));
            // real decorators are kept (dedented to the module level), except one that decides
            // how the member binds its receiver: the backing function is called with the
            // receiver already chosen, so `@classmethod` there would make it uncallable. those
            // and the synthetic modifier markers are consumed by the lowering itself
            for decorator in &func.decorator_list {
                if is_synthetic_decorator(source, decorator)
                    || types.decides_receiver_binding(decorator)
                {
                    continue;
                }
                fragments.push(Fragment::Decorators {
                    span: decorator_lines(source, decorator.range()),
                    indent: line_indent(source, decorator.start()).to_owned(),
                });
            }
            // a property's `get` or `set` is a block of the property, as it is in a class
            let is_accessor = func.property_construct_range().is_some();
            // a decorator a lowering writes goes ahead of the `def`, which an accessor has none of
            if !is_accessor {
                fragments.push(Fragment::Decorators {
                    span: TextRange::empty(definition_keyword(source, func)),
                    indent: line_indent(source, func.name.start()).to_owned(),
                });
            }

            // every call of the member was rewritten to the name ty gives it, so the
            // backing function is declared under that name too
            let name = types
                .extension_backing_function(class, func.name.as_str())
                .unwrap_or_else(|| backing_name(target, ordinal, func.name.as_str()));
            let record = if is_accessor {
                super::properties::accessor_record(func)
            } else {
                FunctionRecord::Renamed {
                    name: func.name.range(),
                }
            };
            let async_prefix = if func.is_async { "async " } else { "" };
            fragments.push(Fragment::Lit(format!("{async_prefix}def ")));
            fragments.push(Fragment::Function(name.clone(), record));
            if let Some(type_params) = func.type_params.as_deref()
                && !self.is_stub
                && keeps_type_parameters(types, func)
            {
                fragments.push(Fragment::Src(type_params.range()));
            }
            fragments.push(Fragment::Lit("(".to_owned()));
            ctx.extension_backing_functions.insert(name);
            parameter_fragments(&func.parameters, self.written, &mut fragments);
            fragments.push(Fragment::Lit(")".to_owned()));

            let marker = format!("{EXTENSION_MARKER} {} {header}", kind_word(kind));
            let (Some(first_stmt), Some(last_stmt)) = (func.body.first(), func.body.last()) else {
                fragments.push(Fragment::Lit(format!(": ...  {marker}")));
                continue;
            };
            // a `get() = expr` accessor's `return` is nowhere in the source
            if is_accessor {
                fragments.push(Fragment::Lit(format!(":  {marker}\n")));
                // a stored field is refused, so a `field` here names nothing
                let backing = property_backing_name(func.name.as_str(), MemberVisibility::Public);
                fragments.extend(self.bodies.fragments(func, "    ", &backing, ctx));
                continue;
            }
            let body_line_start = line_start(source, first_stmt.range().start());
            let inline = source
                [usize::from(body_line_start)..usize::from(first_stmt.range().start())]
                .contains(|c: char| !c.is_whitespace());
            if inline {
                fragments.push(Fragment::Lit(": ".to_owned()));
                fragments.push(Fragment::Src(TextRange::new(
                    first_stmt.range().start(),
                    last_stmt.range().end(),
                )));
                fragments.push(Fragment::Lit(format!("  {marker}")));
            } else {
                fragments.push(Fragment::Lit(format!(":  {marker}\n")));
                fragments.push(Fragment::Src(TextRange::new(
                    body_line_start,
                    last_stmt.range().end(),
                )));
            }
        }

        // a conformance extension also registers its witness table, after the
        // backing functions its entries name. the registration runs as the
        // declaring module is imported, and a stub is never imported
        if !self.is_stub {
            super::conformance::registration_fragments(
                class,
                types,
                ctx,
                &mut fragments,
                !first_member,
            );
        }

        ctx.template_edits.push((class.range, fragments));
    }
}

impl TypeAwarePass for ExtensionBlockPass<'_> {
    /// a member's backing function writes its own header: no annotations, no `raises` clause, no
    /// modifiers of the member or its parameters, no `context` prefixes, the extension's type
    /// parameters as the class's own, and each parameter under the name ty decided
    fn subsumes(&self) -> &'static [super::ast_driver::Lowering] {
        &[
            super::ast_driver::Lowering::Callable,
            super::ast_driver::Lowering::OptionalType,
            super::ast_driver::Lowering::LiteralType,
            super::ast_driver::Lowering::JustFloat,
            super::ast_driver::Lowering::DynamicKeyword,
            super::ast_driver::Lowering::FloatConst,
            super::ast_driver::Lowering::AnonNamedTuple,
            super::ast_driver::Lowering::KwSubscript,
            super::ast_driver::Lowering::LiteralString,
            super::ast_driver::Lowering::ProtocolType,
            super::ast_driver::Lowering::SymbolicTypeOp,
            super::ast_driver::Lowering::TemplateType,
            super::ast_driver::Lowering::TupleLiteralType,
            super::ast_driver::Lowering::TypedDictLiteral,
            super::ast_driver::Lowering::TypeIs,
            super::ast_driver::Lowering::Modifiers,
            super::ast_driver::Lowering::LocalOnce,
            super::ast_driver::Lowering::RaisesClause,
            super::ast_driver::Lowering::ContextParams,
            super::ast_driver::Lowering::GenericPolyfill,
            super::ast_driver::Lowering::TypeParameterName,
            super::ast_driver::Lowering::VisibilityRename,
            super::ast_driver::Lowering::RepeatedUnderscore,
            super::ast_driver::Lowering::TopStar,
        ]
    }

    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        // occurrence index per target name, module-wide — the mangle
        // discriminator shared with ty's `backing_function_name`
        let mut ordinals: HashMap<&str, usize> = HashMap::new();
        for stmt in stmts {
            let Stmt::ClassDef(class) = stmt else {
                continue;
            };
            if !class.is_extension() {
                continue;
            }
            let ordinal = *ordinals
                .entry(class.name.as_str())
                .and_modify(|n| *n += 1)
                .or_insert(0);
            self.lower_block(class, ordinal, types, ctx);
        }
    }
}

/// move the extension backing functions to the module top.
///
/// the block lowering re-emits each backing `def` where its `extension` block
/// stood, so the method bodies keep their source ranges and the sibling passes
/// compose their edits inside them. but a member may be *called* before that
/// position — a plain top-level call resolves left-to-right, so the `def` must
/// precede every use. this runs on the finished output text: it re-parses,
/// finds the top-level functions named in `backing`, the names the block
/// lowering declared them under — each one the module spells nowhere, so none
/// is the module's own — and moves their line blocks to just after the
/// preamble and the leading imports, permuting the line table identically so
/// source maps stay aligned
///
/// `preamble_end` is one past the last byte of the generated preamble. the
/// defs have to stay below it: the preamble carries the runtime helpers a
/// lowered body — or a parameter default, which runs at `def` time — reaches
/// for, and a `def` above them raises `NameError` at import
pub(crate) fn hoist_backing_functions<T: Clone>(
    out: String,
    table: Vec<T>,
    preamble_end: usize,
    backing: &BTreeSet<String>,
) -> (String, Vec<T>) {
    if backing.is_empty() {
        return (out, table);
    }

    let parsed = parse_unchecked_source(&out, PySourceType::Python);
    if !parsed.errors().is_empty() {
        // the output isn't clean python yet (a later phase may still fix it);
        // don't risk a move against a shape we can't trust
        return (out, table);
    }
    let module = parsed.suite();

    // the byte offset of the last byte that stays above the backing functions:
    // the end of the preamble, then of the leading run of the file's own
    // imports (and its docstring)
    let mut insert_offset = preamble_end.saturating_sub(1);
    let own = module
        .iter()
        .skip_while(|stmt| usize::from(stmt.range().end()) <= preamble_end);
    for (index, stmt) in own.enumerate() {
        let is_docstring =
            index == 0 && matches!(stmt, Stmt::Expr(expr) if expr.value.is_string_literal_expr());
        if matches!(stmt, Stmt::Import(_) | Stmt::ImportFrom(_)) || is_docstring {
            insert_offset = usize::from(stmt.range().end());
        } else {
            break;
        }
    }

    // byte ranges of the top-level backing functions (decorators included)
    let backing_names = backing;
    let mut backing: Vec<(usize, usize)> = Vec::new();
    for stmt in module {
        if let Stmt::FunctionDef(func) = stmt
            && backing_names.contains(func.name.as_str())
        {
            let start = func
                .decorator_list
                .first()
                .map_or(func.range().start(), |dec| dec.range().start());
            backing.push((usize::from(start), usize::from(func.range().end())));
        }
    }
    if backing.is_empty() {
        return (out, table);
    }

    // line-block move. the table has one entry per output line, so permuting
    // whole lines keeps it aligned
    let had_trailing_newline = out.ends_with('\n');
    let body = out.strip_suffix('\n').unwrap_or(&out);
    let lines: Vec<&str> = body.split('\n').collect();
    if table.len() != lines.len() {
        // can't map lines to table entries one-to-one; leave order untouched
        // rather than emit a misaligned table
        return (out, table);
    }

    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(body.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let line_of = |offset: usize| match line_starts.binary_search(&offset) {
        Ok(line) => line,
        Err(next) => next - 1,
    };

    let insert_line = if insert_offset == 0 {
        0
    } else {
        line_of(insert_offset.min(body.len())) + 1
    };

    let mut moved: Vec<usize> = Vec::new();
    for (start, end) in &backing {
        let first = line_of(*start);
        let last = line_of(end.saturating_sub(1));
        moved.extend(first..=last);
    }
    let moved_set: BTreeSet<usize> = moved.iter().copied().collect();

    // head (before the insertion point) + the moved defs + the tail, each with
    // the moved lines removed — a permutation of every original line index
    let mut order: Vec<usize> = Vec::with_capacity(lines.len());
    order.extend((0..insert_line).filter(|i| !moved_set.contains(i)));
    order.extend(moved.iter().copied());
    order.extend((insert_line..lines.len()).filter(|i| !moved_set.contains(i)));

    let new_lines: Vec<&str> = order.iter().map(|&i| lines[i]).collect();
    let new_table: Vec<T> = order.iter().map(|&i| table[i].clone()).collect();

    let mut result = new_lines.join("\n");
    if had_trailing_newline {
        result.push('\n');
    }
    (result, new_table)
}

/// the edit that lets another argument be written beside a generator expression that is the only
/// argument of a call, and so is written without parentheses of its own
pub(super) fn lone_generator_edit(
    arguments: &ast::Arguments,
) -> Option<(TextRange, Vec<Fragment>)> {
    let ([generator], []) = (&*arguments.args, &*arguments.keywords) else {
        return None;
    };
    (generator.is_generator_expr() && needs_parentheses_as_argument(generator)).then(|| {
        (
            generator.range(),
            vec![Fragment::Operand(Operand::element(generator))],
        )
    })
}

/// whether `attribute` is read through a basedpython optional chain: written `a?.b`, or off a
/// link of one
fn is_chain_access(attribute: &ast::ExprAttribute) -> bool {
    attribute.optional || is_optional_chain_link(&attribute.value)
}

/// what an extension method is called or bound through: the member's access itself, or the
/// subscript of it that names its type arguments
///
/// the callee passes through a template as source, where [`backing_function_edit`] writes the
/// backing function in place of the access. so a lowering of the callee applies to the backing
/// function, be it type arguments put after it, a wrapper around it, or a subscript erased
fn method_access(callee: &Expr) -> Option<&ast::ExprAttribute> {
    match callee {
        Expr::Attribute(attribute) => Some(attribute),
        Expr::Subscript(subscript) => subscript.value.as_attribute_expr(),
        _ => None,
    }
}

/// the edit that writes the backing function of `info` in place of `access`, the reference of
/// the member in a callee that passes through a template as source
pub(super) fn backing_function_edit(
    access: TextRange,
    info: &ty_python_semantic::ExtensionAttributeInfo,
) -> (TextRange, Vec<Fragment>) {
    (access, vec![Fragment::Lit(info.function.clone())])
}

/// The fragments a call of an extension method lowers to, given the fragments that produce its
/// receiver: `callee`, which [`backing_function_edit`] makes the backing function, called with
/// the receiver and the call's `arguments`. what another lowering adds to the arguments is
/// written with them.
///
/// A `class def` is handed the class object, through `type(…)` when the receiver is an
/// instance, and a `static def` no receiver at all.
pub(super) fn extension_call_fragments(
    written: WrittenNames,
    info: &ty_python_semantic::ExtensionAttributeInfo,
    callee: TextRange,
    receiver: &[Fragment],
    arguments: TextRange,
) -> Vec<Fragment> {
    let mut fragments = vec![Fragment::Callee(callee)];
    match info.kind {
        ExtensionMemberKind::StaticMethod => {
            fragments.push(Fragment::Src(arguments));
            return fragments;
        }
        ExtensionMemberKind::ClassMethod if !info.receiver_is_class => {
            fragments.push(Fragment::Lit(format!("({}(", written.builtin("type"))));
            fragments.extend_from_slice(receiver);
            fragments.push(Fragment::Lit(")".to_owned()));
        }
        _ => {
            fragments.push(Fragment::Lit("(".to_owned()));
            fragments.extend_from_slice(receiver);
        }
    }
    fragments.push(Fragment::ArgumentsAfter(arguments));
    fragments
}

/// whether the extension member `info` is a method, a call of which is written as a call of its
/// backing function. a call of a property is a call of the value it reads
pub(super) fn is_method(info: &ty_python_semantic::ExtensionAttributeInfo) -> bool {
    !matches!(
        info.kind,
        ExtensionMemberKind::Property | ExtensionMemberKind::StaticProperty
    )
}

/// the extension method `callee` reaches, where the reference is rewritten whole. one through an
/// optional chain is written by the chain's lowering, which reads the receiver that is present
fn accessed_extension_method<'ast>(
    types: &dyn TypeInfo,
    callee: &'ast Expr,
) -> Option<(
    &'ast ast::ExprAttribute,
    ty_python_semantic::ExtensionAttributeInfo,
)> {
    let attribute = method_access(callee)?;
    if !attribute.ctx.is_load() || is_chain_access(attribute) {
        return None;
    }
    let info = types.extension_attribute_info(attribute)?;
    is_method(&info).then_some((attribute, info))
}

/// whether `callee` reaches an extension method, through an optional chain or not. what wraps the
/// callee of such a call is written where the callee passes through as source
pub(super) fn reaches_extension_method(types: &dyn TypeInfo, callee: &Expr) -> bool {
    method_access(callee)
        .and_then(|attribute| types.extension_attribute_info(attribute))
        .is_some_and(|info| is_method(&info))
}

/// whether a call of `callee` is lowered to one that passes a receiver ahead of the arguments
/// the source writes, so that each of those is one position further on
pub(super) fn passes_receiver_first(types: &dyn TypeInfo, callee: &Expr) -> bool {
    method_access(callee)
        .and_then(|attribute| types.extension_attribute_info(attribute))
        .or_else(|| unqualified_extension_method(types, callee).map(|(_, info)| info))
        .is_some_and(|info| is_method(&info) && info.kind != ExtensionMemberKind::StaticMethod)
}

/// The fragments an extension member *reference* lowers to, given the fragments
/// that produce its receiver.
///
/// Shared by the attribute form (`xs.second`, whose receiver is a source span)
/// and the unqualified form inside a trailing-lambda block (`second`, whose
/// receiver is the block's receiver parameter). `function` is what writes the backing
/// function. Returns whether the member needs `functools`, which the caller must then import.
pub(super) fn member_reference_fragments(
    info: &ty_python_semantic::ExtensionAttributeInfo,
    function: Fragment,
    receiver: &[Fragment],
    functools: &str,
    written: WrittenNames,
) -> (Vec<Fragment>, bool) {
    let mut fragments = Vec::new();
    let mut needs_functools = false;
    match info.kind {
        // a property is *read*, so the reference is the call itself
        ExtensionMemberKind::Property => {
            fragments.push(function);
            fragments.push(Fragment::Lit("(".to_owned()));
            fragments.extend_from_slice(receiver);
            fragments.push(Fragment::Lit(")".to_owned()));
        }
        // a class-level property reads like an instance one but its backing
        // function takes the class, so an instance receiver has to be widened
        ExtensionMemberKind::StaticProperty => {
            fragments.push(function);
            fragments.push(Fragment::Lit("(".to_owned()));
            if info.receiver_is_class {
                fragments.extend_from_slice(receiver);
            } else {
                fragments.push(Fragment::Lit(format!("{}(", written.builtin("type"))));
                fragments.extend_from_slice(receiver);
                fragments.push(Fragment::Lit(")".to_owned()));
            }
            fragments.push(Fragment::Lit(")".to_owned()));
        }
        // a `static def` takes no receiver at all
        ExtensionMemberKind::StaticMethod => {
            fragments.push(function);
        }
        // an unapplied member reference: bind the receiver the way the bound
        // method would have
        ExtensionMemberKind::Method | ExtensionMemberKind::ClassMethod => {
            needs_functools = true;
            fragments.push(Fragment::Lit(format!("{functools}.partial(")));
            fragments.push(function);
            fragments.push(Fragment::Lit(", ".to_owned()));
            if info.kind == ExtensionMemberKind::ClassMethod && !info.receiver_is_class {
                fragments.push(Fragment::Lit(format!("{}(", written.builtin("type"))));
                fragments.extend_from_slice(receiver);
                fragments.push(Fragment::Lit(")".to_owned()));
            } else {
                fragments.extend_from_slice(receiver);
            }
            fragments.push(Fragment::Lit(")".to_owned()));
        }
    }
    (fragments, needs_functools)
}

/// rewrites attribute accesses that ty resolved to extension members
struct ExtensionCallLower<'a> {
    types: &'a dyn TypeInfo,
    written: WrittenNames<'a>,
    /// the name the `functools` module is imported under
    functools: String,
    edits: Vec<(TextRange, Vec<Fragment>)>,
    imports: BTreeSet<String>,
    needs_functools: bool,
    /// the callees a rewrite of what is around them has written, so the visit of
    /// them doesn't rewrite them a second time
    handled: Vec<TextRange>,
}

impl<'a> ExtensionCallLower<'a> {
    fn new(types: &'a dyn TypeInfo, written: WrittenNames<'a>) -> Self {
        Self {
            types,
            written,
            functools: written.imported_module("functools"),
            edits: Vec::new(),
            imports: BTreeSet::new(),
            needs_functools: false,
            handled: Vec::new(),
        }
    }

    fn note_import(&mut self, info: &ty_python_semantic::ExtensionAttributeInfo) {
        if let Some(import) = &info.import {
            self.imports.insert(import.statement());
        }
    }

    /// write the reference of an extension member at `range`, whose backing function `function`
    /// writes
    fn lower_reference(
        &mut self,
        range: TextRange,
        attribute: &ast::ExprAttribute,
        info: &ty_python_semantic::ExtensionAttributeInfo,
        function: Fragment,
    ) {
        self.note_import(info);
        let receiver = [Fragment::argument(&attribute.value)];
        let (fragments, needs_functools) =
            member_reference_fragments(info, function, &receiver, &self.functools, self.written);
        self.needs_functools |= needs_functools;
        self.edits.push((range, fragments));
    }
}

impl<'ast> Visitor<'ast> for ExtensionCallLower<'_> {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        match expr {
            Expr::Call(call)
                if let Some((attr, info)) = accessed_extension_method(self.types, &call.func) =>
            {
                self.handled.extend([call.func.range(), attr.range()]);
                self.note_import(&info);
                self.edits.push((
                    call.range(),
                    extension_call_fragments(
                        self.written,
                        &info,
                        call.func.range(),
                        &[Fragment::argument(&attr.value)],
                        call.arguments.range(),
                    ),
                ));
                self.edits.push(backing_function_edit(attr.range(), &info));
                self.edits.extend(lone_generator_edit(&call.arguments));
            }
            // the type arguments of a method that isn't called go to its backing function
            Expr::Subscript(subscript)
                if !self.handled.contains(&subscript.range())
                    && let Some((attr, info)) = accessed_extension_method(self.types, expr) =>
            {
                self.handled.push(attr.range());
                self.lower_reference(
                    subscript.range(),
                    attr,
                    &info,
                    Fragment::Callee(subscript.range()),
                );
                self.edits.push(backing_function_edit(attr.range(), &info));
            }
            Expr::Attribute(attr)
                if attr.ctx.is_load()
                    && !self.handled.contains(&attr.range())
                    && !is_chain_access(attr)
                    && let Some(info) = self.types.extension_attribute_info(attr) =>
            {
                let function = Fragment::Lit(info.function.clone());
                self.lower_reference(attr.range(), attr, &info, function);
            }
            Expr::UnaryOp(_) | Expr::BinOp(_) | Expr::Compare(_) => self.lower_operator(expr),
            _ => {}
        }
        walk_expr(self, expr);
    }
}

impl ExtensionCallLower<'_> {
    /// rewrite an operator whose dunder an extension supplies to the call it
    /// resolves to: `+text` → `_by_ext__str____pos__(text)`, `a in b` →
    /// `_by_ext__B____contains__(b, a)`
    fn lower_operator(&mut self, expr: &Expr) {
        let Some(rewrite) = self.types.extension_operator_info(expr) else {
            return;
        };
        let Some((left, right)) = operator_operands(expr) else {
            return;
        };
        self.note_import(&rewrite.info);
        let (receiver, argument) = match (rewrite.reflected, right) {
            (true, Some(right)) => (right, Some(left)),
            (true, None) => return,
            (false, right) => (left, right),
        };
        // a membership test is `bool(b.__contains__(a))` — python coerces the
        // dunder's result, and negates it for `not in`
        let wrapper = match expr {
            Expr::Compare(compare) => match compare.ops.as_ref() {
                [ast::CmpOp::In] => Some(""),
                [ast::CmpOp::NotIn] => Some("not "),
                _ => None,
            },
            _ => None,
        };
        let mut fragments = Vec::new();
        if let Some(wrapper) = wrapper {
            fragments.push(Fragment::Lit(format!(
                "{wrapper}{}(",
                self.written.builtin("bool")
            )));
        }
        fragments.push(Fragment::Lit(format!("{}(", rewrite.info.function)));
        fragments.push(Fragment::argument(receiver));
        if let Some(argument) = argument {
            fragments.push(Fragment::Lit(", ".to_owned()));
            fragments.push(Fragment::argument(argument));
        }
        fragments.push(Fragment::Lit(")".to_owned()));
        if wrapper.is_some() {
            fragments.push(Fragment::Lit(")".to_owned()));
        }
        self.edits.push((expr.range(), fragments));
    }
}

/// the operands of an operator expression the extension rewrite handles, as
/// `(left, right)`. `None` for a comparison chain, which the checker also
/// leaves alone — it is two calls joined by a short-circuit, a different rewrite
fn operator_operands(expr: &Expr) -> Option<(&Expr, Option<&Expr>)> {
    match expr {
        Expr::UnaryOp(unary) => Some((&unary.operand, None)),
        Expr::BinOp(binary) => Some((&binary.left, Some(&binary.right))),
        Expr::Compare(compare) => compare
            .as_single()
            .map(|(left, _, right)| (left, Some(right))),
        _ => None,
    }
}

pub(crate) struct ExtensionCallPass<'src> {
    pub(crate) written: WrittenNames<'src>,
}

impl TypeAwarePass for ExtensionCallPass<'_> {
    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        let mut inner = ExtensionCallLower::new(types, self.written);
        for stmt in stmts {
            inner.visit_stmt(stmt);
        }
        if inner.edits.is_empty() {
            return;
        }
        if inner.needs_functools {
            ctx.required_imports
                .push(self.written.import_module("functools"));
        }
        ctx.required_imports.extend(inner.imports);
        ctx.template_edits.extend(inner.edits);
    }
}

#[cfg(test)]
mod tests {
    use indoc::indoc;
    use ruff_python_ast::PythonVersion;

    use crate::{Config, transpile};

    fn check(input: &str) -> String {
        transpile(input, &Config::test_default()).unwrap()
    }

    #[test]
    fn method_lowers_to_backing_function() {
        let out = check(
            "extension list:\n    def second(self) -> Element:\n        return self[1]\n\nxs = [1, 2, 3]\nprint(xs.second())\n",
        );
        assert!(
            out.contains("def _by_ext__list__second(self):  # basedpython: extension method list"),
            "got:\n{out}"
        );
        assert!(out.contains("return self[1]"), "got:\n{out}");
        assert!(
            out.contains("print(_by_ext__list__second(xs))"),
            "got:\n{out}"
        );
        assert!(!out.contains("extension list"), "got:\n{out}");
    }

    /// the backing function declares the member's parameters as python binds them, and
    /// two parameters named `_` are a `SyntaxError` there. the numbered one is
    /// positional-only, as it is on any `def`
    #[test]
    fn a_repeated_underscore_in_a_member_is_numbered() {
        let out = check(
            "extension list:\n    def pick(self, _: int, _: int, i: int) -> Element:\n        return self[i]\n",
        );
        assert!(
            out.contains("def _by_ext__list__pick(self, _, _2, /, i):"),
            "got:\n{out}"
        );
    }

    /// what a lowering inserts at the end of a parameter follows it in the backing function
    #[test]
    fn a_member_with_a_required_parameter_after_a_default() {
        let out = check(indoc! {"
            extension str:
                def each(self, _: int, _: int = (2), n: int, *, f: (str) -> None):
                    f(self * n)
        "});
        assert!(
            out.contains("def _by_ext__str__each(self, _, _2=2, /, n = _MISSING, *, f):"),
            "{out}"
        );
        assert!(out.contains("    if n is _MISSING:\n"), "{out}");
    }

    #[test]
    fn an_async_method_lowers_to_an_async_backing_function() {
        let out = check(
            "async def main() -> None:\n    print(await \"a\".later())\n\nextension str:\n    async def later(self) -> str:\n        return self.upper()\n",
        );
        assert!(
            out.contains("async def _by_ext__str__later(self):"),
            "{out}"
        );
        assert!(
            out.contains("print(await _by_ext__str__later(\"a\"))"),
            "{out}"
        );
    }

    #[test]
    fn backing_function_is_hoisted_above_an_earlier_call() {
        // a member called before the block's source position must still resolve
        // — the backing `def` is hoisted to the module top
        let out =
            check("\"asdf\".foo()\n\nextension str:\n    def foo(self):\n        print(\"hi\")\n");
        let def_at = out
            .find("def _by_ext__str__foo")
            .expect("backing def present");
        let call_at = out
            .find("_by_ext__str__foo(\"asdf\")")
            .expect("call rewritten");
        assert!(
            def_at < call_at,
            "backing def must precede its call, got:\n{out}"
        );
    }

    #[test]
    fn call_arguments_follow_the_receiver() {
        let out = check(
            "extension list:\n    def first_or(self, default: Element) -> Element:\n        return self[0] if self else default\n\nxs = [1]\nprint(xs.first_or(9))\n",
        );
        assert!(
            out.contains("print(_by_ext__list__first_or(xs, 9))"),
            "got:\n{out}"
        );
        // annotations are dropped from the backing function — its parameters
        // reference type variables with no runtime binding
        assert!(
            out.contains("def _by_ext__list__first_or(self, default):"),
            "got:\n{out}"
        );
    }

    #[test]
    fn property_access_drops_the_parentheses() {
        let out = check(
            "extension str:\n    @property\n    def shouty(self) -> str:\n        return self.upper()\n\nname = \"hi\"\nprint(name.shouty)\n",
        );
        assert!(
            out.contains("def _by_ext__str__shouty(self):  # basedpython: extension property str"),
            "got:\n{out}"
        );
        assert!(!out.contains("@property"), "got:\n{out}");
        assert!(
            out.contains("print(_by_ext__str__shouty(name))"),
            "got:\n{out}"
        );
    }

    /// an accessor block's body is synthesized, so it is rendered rather than passed
    /// through — a `get() = expr` accessor's `return` exists only in the AST
    #[test]
    fn accessor_block_property_keeps_its_return() {
        let out = check(
            "class A: ...\n\nextension A:\n    let size: int\n        get() = 1\n\nprint(A().size)\n",
        );
        assert!(
            out.contains("def _by_ext__A__size(self):  # basedpython: extension property A"),
            "got:\n{out}"
        );
        assert!(out.contains("    return 1"), "got:\n{out}");
        assert!(out.contains("print(_by_ext__A__size(A()))"), "got:\n{out}");
    }

    /// a `static let` member needs no descriptor in an extension: the access site is
    /// rewritten, so the class object is simply passed to the backing function
    #[test]
    fn static_property_passes_the_class() {
        let out = check(
            "class A: ...\n\nextension A:\n    static let kind: str\n        get() = \"a\"\n\nprint(A.kind)\nprint(A().kind)\n",
        );
        assert!(
            out.contains("def _by_ext__A__kind(cls):  # basedpython: extension staticproperty A"),
            "got:\n{out}"
        );
        assert!(out.contains("print(_by_ext__A__kind(A))"), "got:\n{out}");
        // an instance receiver is widened to its class, like a `class def` member
        assert!(
            out.contains("print(_by_ext__A__kind(type(A())))"),
            "got:\n{out}"
        );
        // the plain-class descriptor is not needed here and must not be emitted
        assert!(!out.contains("class _by_static_property"), "got:\n{out}");
    }

    fn check_at_313(input: &str) -> String {
        let config = Config {
            min_version: PythonVersion::PY313,
            ..Config::test_default()
        };
        transpile(input, &config).unwrap()
    }

    /// `local` and `once` are the checker's, in a member's header as in any other
    #[test]
    fn parameter_modifiers_are_left_out() {
        let out = check(
            "extension str:\n    def each(self, local n: int, once local f: (once str) -> None) -> None:\n        f(self)\n\n\"ab\".each(1):\n    print(it)\n",
        );
        assert!(out.contains("def _by_ext__str__each(self, n, f):"), "{out}");
        assert!(
            out.contains("_by_ext__str__each(\"ab\", 1, f=_trailing_lambda_0)"),
            "{out}"
        );
    }

    /// the receiver is an argument of the backing function, ahead of the ones that are tested
    #[test]
    fn a_member_solved_for_each_alternative_of_an_argument() {
        let out = check_at_313(indoc! {r#"
            extension str:
                def kind[T in (int, str)](self, x: T) -> object:
                    return T

                static def fixed[T in (int, str)](x: T) -> object:
                    return T

            def on(f: str.() -> None):
                f("r")

            def f(x: int | str):
                "s".kind(x)
                "s".kind(x=x)
                str.fixed(x)
                on:
                    kind(x)
        "#});
        let by_position = "_by_f[int] if isinstance(_by_0, int) else _by_f[str] if isinstance(_by_0, str) else None)";
        let picked = |function: &str, parameters: &str| {
            format!(
                "_by_overloaded({function}, lambda _by_f, {parameters}/, **_by_k: {by_position}"
            )
        };
        for written in [
            picked("_by_ext__str__kind", "_by_r, _by_0, ") + "(\"s\", x)",
            picked("_by_ext__str__fixed", "_by_0, ") + "(x)",
            picked("_by_ext__str__kind", "_by_r, _by_0, ") + "(_by_self, x)",
            "lambda _by_f, _by_r, /, **_by_k: _by_f[int] if isinstance(_by_k[\"x\"], int)"
                .to_owned(),
        ] {
            assert!(out.contains(&written), "{written} in {out}");
        }
    }

    /// a member that reads its own type parameter is a reified generic: it keeps the parameter,
    /// and a call gives the type argument to the backing function
    #[test]
    fn a_member_that_reads_its_own_type_parameter() {
        let out = check_at_313(indoc! {r#"
            extension str:
                def kind[T: object](self, x: T) -> object:
                    return T

            a: str? = "s"
            "s".kind(1)
            "s".kind[str]("x")
            ("s".kind)(1)
            f = "s".kind[int]
            a?.kind(1)
            a?.kind[str]("x")
            (a?.kind)(1)
            g = a?.kind[int]
        "#});
        for written in [
            "\n@generic  # basedpython: reified\ndef _by_ext__str__kind[T: object](self, x):  # basedpython: extension method str\n        return T\n",
            "\n_by_ext__str__kind[_by_lit(1)](\"s\", 1)\n",
            "\n_by_ext__str__kind[str](\"s\", \"x\")\n",
            "\n_by_ext__str__kind[_by_lit(1)](\"s\", 1)\nf = ",
            "\nf = functools.partial(_by_ext__str__kind[int], \"s\")\n",
            "\n(None if a is None else _by_ext__str__kind[_by_lit(1)](a, 1))\n",
            "\n(None if a is None else _by_ext__str__kind[str](a, \"x\"))\n",
            "\n(None if a is None else (_by_ext__str__kind[_by_lit(1)](a, 1)))\n",
            "\ng = (None if a is None else functools.partial(_by_ext__str__kind[int], a))\n",
        ] {
            assert!(out.contains(written), "{written} in {out}");
        }
    }

    /// a type argument an erased member is given is erased from the call of its backing function
    #[test]
    fn an_erased_type_argument_of_a_member() {
        let out = check(
            "extension str:\n    def pair[T](self, x: T) -> T:\n        return x\n\n\"s\".pair[int](1)\nf = \"s\".pair[int]\n",
        );
        assert!(out.contains("def _by_ext__str__pair(self, x):"), "{out}");
        assert!(out.contains("\n_by_ext__str__pair(\"s\", 1)\n"), "{out}");
        assert!(
            out.contains("\nf = functools.partial(_by_ext__str__pair, \"s\")\n"),
            "{out}"
        );
    }

    /// the checker's own decorators are left out, and every other keeps its line
    #[test]
    fn checker_markers_are_left_out() {
        let out = check(indoc! {r#"
            def deco[F](f: F) -> F:
                return f

            extension str:
                @deco
                @ignorable_return_value  # the text is what is wanted
                @deco  # again
                def show(self) -> int:
                    return 1

                @ignorable_return_value
                async def later(self) -> int:
                    return 1

                @must_use_return_value
                static def made() -> int:
                    return 1
        "#});
        for written in [
            "\n@deco\n@deco  # again\ndef _by_ext__str__show(self):",
            "\nasync def _by_ext__str__later(self):",
            "\ndef _by_ext__str__made():",
        ] {
            assert!(out.contains(written), "{written} in {out}");
        }
        assert!(!out.contains("return_value"), "{out}");
    }

    /// a decorator a lowering writes above the member is written above its backing function
    #[test]
    fn a_raises_clause_is_guarded() {
        let config = Config {
            runtime_raises_checks: true,
            min_version: PythonVersion::PY313,
            ..Config::test_default()
        };
        let out = transpile(
            indoc! {r#"
                def deco[F](f: F) -> F:
                    return f

                extension str:
                    @deco
                    def parsed[T](self, x: T) -> object raises ValueError:
                        return T
            "#},
            &config,
        )
        .unwrap();
        assert!(
            out.contains("\n@deco\n@_by_raises(ValueError, \"parsed\")\n@generic  # basedpython: reified\ndef _by_ext__str__parsed[T](self, x):  #"),
            "{out}"
        );
    }

    /// the arguments pass through with their layout, a trailing comma and comments included
    #[test]
    fn arguments_keep_their_layout() {
        let out = check(
            "extension str:\n    def m(self, *xs: object) -> None: ...\n\n\"s\".m(\n    1,\n    2,  # two\n)\n\"s\".m( )\n\"s\".m(x for x in [1])\n",
        );
        assert!(
            out.contains("\n_by_ext__str__m(\"s\",\n    1,\n    2,  # two\n)\n_by_ext__str__m(\"s\")\n_by_ext__str__m(\"s\", (x for x in [1]))\n"),
            "{out}"
        );
    }

    #[test]
    fn conditional_extension_keeps_bounds_in_marker() {
        let out = check(
            "extension list[Element: int]:\n    def total(self) -> int:\n        return sum(self)\n\nxs = [1, 2]\nprint(xs.total())\n",
        );
        assert!(
            out.contains(
                "def _by_ext__list__total(self):  # basedpython: extension method list[Element: int]"
            ),
            "got:\n{out}"
        );
        assert!(
            out.contains("print(_by_ext__list__total(xs))"),
            "got:\n{out}"
        );
    }

    #[test]
    fn same_target_extensions_get_ordinals() {
        let out = check(
            "extension list[Element: int]:\n    def total(self) -> int:\n        return sum(self)\n\nextension list[Element: str]:\n    def total(self) -> str:\n        return \"\".join(self)\n\nints = [1, 2]\nwords = [\"a\"]\nprint(ints.total())\nprint(words.total())\n",
        );
        assert!(
            out.contains("def _by_ext__list__total(self):"),
            "got:\n{out}"
        );
        assert!(
            out.contains("def _by_ext2__list__total(self):"),
            "got:\n{out}"
        );
        assert!(
            out.contains("print(_by_ext__list__total(ints))"),
            "got:\n{out}"
        );
        assert!(
            out.contains("print(_by_ext2__list__total(words))"),
            "got:\n{out}"
        );
    }

    /// a backing function is named past what the module spells, as every name a lowering
    /// binds is: the module's own `_by_ext__list__second` keeps its name, and the member moves
    /// on to the next ordinal, which the reverse transform reads past
    #[test]
    fn a_backing_function_name_the_module_spells_is_passed_over() {
        let out = check(
            "def _by_ext__list__second(xs: list[int]) -> str:\n    return \"mine\"\n\nextension list:\n    def second(self) -> Element:\n        return self[1]\n\nprint(_by_ext__list__second([1]))\nprint([1, 2].second())\n",
        );
        assert!(
            out.contains("def _by_ext2__list__second(self):"),
            "got:\n{out}"
        );
        assert!(
            out.contains("print(_by_ext__list__second([1]))")
                && out.contains("print(_by_ext2__list__second([1, 2]))"),
            "got:\n{out}"
        );
    }

    /// a `private` symbol is emitted under a name with a leading underscore, which is past what
    /// the module spells too, so it is kept clear of the backing functions' names
    #[test]
    fn a_private_symbol_is_kept_clear_of_a_backing_function() {
        let out = check(
            "private def by_ext__list__second() -> str:\n    return \"private\"\n\nextension list:\n    def second(self) -> Element:\n        return self[1]\n\nprint(by_ext__list__second(), [1, 2].second())\n",
        );
        assert!(
            out.contains("def _by_ext__list__second(self):")
                && out.contains("def _by_ext__list__second2() -> str:"),
            "got:\n{out}"
        );
        assert!(
            out.contains("print(_by_ext__list__second2(), _by_ext__list__second([1, 2]))"),
            "got:\n{out}"
        );
    }

    /// only the backing functions the block lowering declared move to the module top. a
    /// function of the module's own whose name happens to start the same way stays where it
    /// was written, under the decorator it reads
    #[test]
    fn a_function_of_the_modules_own_is_not_hoisted() {
        let out = check(
            "def my_deco(f):\n    return f\n\n@my_deco\ndef _by_extract() -> int:\n    return 1\n\nextension list:\n    def second(self) -> Element:\n        return self[1]\n\nprint(_by_extract(), [1, 2].second())\n",
        );
        let deco = out.find("def my_deco").expect("the decorator");
        let own = out.find("@my_deco").expect("the decorated function");
        assert!(deco < own, "got:\n{out}");
    }

    #[test]
    fn unapplied_method_reference_becomes_partial() {
        let out = check(
            "extension list:\n    def second(self) -> Element:\n        return self[1]\n\nxs = [1, 2]\nf = xs.second\nprint(f())\n",
        );
        assert!(
            out.contains("f = functools.partial(_by_ext__list__second, xs)"),
            "got:\n{out}"
        );
        assert!(out.contains("import functools"), "got:\n{out}");
    }

    #[test]
    fn nested_lowerings_compose_inside_member_bodies() {
        // the member body's own basedpython constructs still lower: the body
        // passes through as a source span with nested edits applied
        let out = check(
            "extension list:\n    def head(self) -> Element?:\n        return self[0] if self else None\n\nxs = [1]\nprint(xs.head())\n",
        );
        assert!(
            out.contains("def _by_ext__list__head(self):"),
            "got:\n{out}"
        );
        assert!(
            out.contains("print(_by_ext__list__head(xs))"),
            "got:\n{out}"
        );
    }

    #[test]
    fn extension_method_calling_another_extension_member() {
        let out = check(
            "extension list:\n    def second(self) -> Element:\n        return self[1]\n    def second_twice(self) -> Element:\n        return self.second()\n\nxs = [1, 2]\nprint(xs.second_twice())\n",
        );
        assert!(
            out.contains("return _by_ext__list__second(self)"),
            "got:\n{out}"
        );
    }

    #[test]
    fn real_attributes_win_over_extensions() {
        let out = check(
            "class Widget:\n    def label(self) -> str:\n        return \"real\"\n\nextension Widget:\n    def label(self) -> int:\n        return 0\n\nw = Widget()\nprint(w.label())\n",
        );
        assert!(out.contains("print(w.label())"), "got:\n{out}");
    }

    #[test]
    fn static_and_class_members_bind_the_class_object() {
        let out = check(
            "extension str:\n    static def joined(parts: list[str]) -> str:\n        return \"-\".join(parts)\n    class def empty(cls) -> str:\n        return cls()\n\nprint(str.joined([\"a\", \"b\"]))\nprint(str.empty())\n",
        );
        assert!(
            out.contains("def _by_ext__str__joined(parts):  # basedpython: extension static str"),
            "got:\n{out}"
        );
        assert!(
            out.contains("def _by_ext__str__empty(cls):  # basedpython: extension classmethod str"),
            "got:\n{out}"
        );
        // a static member drops the receiver; a classmethod receives the class
        assert!(
            out.contains("print(_by_ext__str__joined([\"a\", \"b\"]))"),
            "got:\n{out}"
        );
        assert!(
            out.contains("print(_by_ext__str__empty(str))"),
            "got:\n{out}"
        );
    }

    #[test]
    fn a_call_inside_a_class_body_is_not_name_mangled() {
        // python mangles any `__name` reference in a class body, so the backing
        // function must carry a single leading underscore
        let out = check(
            "extension list:\n    def second(self) -> Element:\n        return self[1]\n\nclass Holder:\n    value: int = [1, 2, 3].second()\n",
        );
        assert!(
            out.contains("value: int = _by_ext__list__second([1, 2, 3])"),
            "got:\n{out}"
        );
        assert!(!out.contains("__by_ext"), "got:\n{out}");
    }

    /// the call template replaces the whole call, so `context_params`' own
    /// injection (anchored to the closing paren) is inside the replaced range —
    /// the extension lowering has to fill the parameter itself, or the emitted
    /// call raises `TypeError` for the missing argument
    #[test]
    fn a_context_parameter_of_an_extension_member_is_filled() {
        let out = check(
            "extension str:\n    def foo(self, context val: int) -> None:\n        print(val)\n\ncontext a = 2\n\"asdf\".foo()\n",
        );
        assert!(
            out.contains("_by_ext__str__foo(\"asdf\", val=a)"),
            "got:\n{out}"
        );
    }

    #[test]
    fn a_context_parameter_follows_the_explicit_arguments() {
        let out = check(
            "extension str:\n    def foo(self, n: int, context val: int) -> None:\n        print(val)\n\ncontext a = 2\n\"asdf\".foo(1)\n",
        );
        assert!(
            out.contains("_by_ext__str__foo(\"asdf\", 1, val=a)"),
            "got:\n{out}"
        );
    }

    #[test]
    fn a_context_parameter_of_a_static_extension_member_is_filled() {
        let out = check(
            "class W: ...\n\nextension W:\n    static def make(context val: int) -> None:\n        print(val)\n\ncontext a = 2\nW.make()\n",
        );
        assert!(out.contains("_by_ext__W__make(val=a)"), "got:\n{out}");
    }

    #[test]
    fn a_unary_operator_lowers_to_its_backing_function() {
        let out = check(
            "extension str:\n    def __pos__(self) -> str:\n        return self\n\nprint(+\"asdf\")\n",
        );
        assert!(
            out.contains("print(_by_ext__str____pos__(\"asdf\"))"),
            "got:\n{out}"
        );
    }

    #[test]
    fn a_binary_operator_lowers_to_its_backing_function() {
        let out = check(
            "class Money: ...\n\nextension Money:\n    def __add__(self, other: Money) -> Money:\n        return self\n\ndef f(a: Money, b: Money) -> Money:\n    return a + b\n",
        );
        assert!(
            out.contains("return _by_ext__Money____add__(a, b)"),
            "got:\n{out}"
        );
    }

    #[test]
    fn a_reflected_binary_operator_takes_the_right_operand_as_receiver() {
        let out = check(
            "class Money: ...\n\nextension Money:\n    def __radd__(self, other: int) -> Money:\n        return self\n\ndef f(a: Money) -> Money:\n    return 1 + a\n",
        );
        assert!(
            out.contains("return _by_ext__Money____radd__(a, 1)"),
            "got:\n{out}"
        );
    }

    /// python coerces `__contains__`'s result and negates it for `not in`, so
    /// the lowered call has to do the same
    #[test]
    fn a_membership_test_lowers_against_the_container() {
        let source = "class Wallet: ...\n\nextension Wallet:\n    def __contains__(self, n: int) -> int:\n        return n\n\ndef f(w: Wallet) -> bool:\n    return 1 in w\n\ndef g(w: Wallet) -> bool:\n    return 1 not in w\n";
        let out = check(source);
        assert!(
            out.contains("return bool(_by_ext__Wallet____contains__(w, 1))"),
            "got:\n{out}"
        );
        assert!(
            out.contains("return not bool(_by_ext__Wallet____contains__(w, 1))"),
            "got:\n{out}"
        );
    }

    #[test]
    fn an_operator_the_operand_supports_is_untouched() {
        let out = check(
            "extension str:\n    def __add__(self, other: int) -> str:\n        return self\n\ndef f(s: str) -> str:\n    return s + s\n",
        );
        assert!(out.contains("return s + s"), "got:\n{out}");
    }

    /// a block puts its receiver's members in scope unqualified; an extension
    /// of the receiver's type supplies members too, and they lower to the
    /// backing function bound to the block's receiver
    #[test]
    fn an_unqualified_extension_member_lowers_inside_a_block() {
        let out = check(
            "class Tag: ...\n\nclass Doc:\n    def div(self, block: Tag.() -> None) -> None:\n        block(Tag())\n\nextension Tag:\n    def p(self, block: Tag.() -> None) -> None:\n        block(self)\n\ndef build(doc: Doc) -> None:\n    doc.div:\n        p:\n            print(1)\n",
        );
        assert!(
            out.contains("functools.partial(_by_ext__Tag__p, _by_self)"),
            "got:\n{out}"
        );
        assert!(out.contains("import functools"), "got:\n{out}");
    }

    #[test]
    fn an_unqualified_member_that_reads_its_own_type_parameter() {
        let out = check_at_313(indoc! {"
            extension int:
                def kind[T](self, x: T) -> object:
                    return T

            def run(block: int.() -> None):
                block(1)

            def go(n: int):
                run:
                    print(kind(n), kind[int](n), kind[int], kind)
        "});
        assert!(
            out.contains(
                "print(_by_ext__int__kind[int](_by_self, n), _by_ext__int__kind[int](_by_self, n), \
                 functools.partial(_by_ext__int__kind[int], _by_self), \
                 functools.partial(_by_ext__int__kind, _by_self))"
            ),
            "{out}"
        );
    }

    /// what is inserted ahead of a receiver goes with it into the arguments
    #[test]
    fn an_awaited_receiver() {
        let out = check(indoc! {"
            extension str:
                def times(self, n: int) -> str:
                    return self * n

            async def later() -> str:
                return 'a'

            async def main():
                print(later().await.times(2))
                print(later().await.upper().times(2))
                f = later().await.times
        "});
        for written in [
            "print(_by_ext__str__times((await later()), 2))",
            "print(_by_ext__str__times((await later()).upper(), 2))",
            "f = functools.partial(_by_ext__str__times, (await later()))",
        ] {
            assert!(out.contains(written), "{written} in {out}");
        }
    }

    #[test]
    fn an_unqualified_extension_property_lowers_to_a_call() {
        let out = check(
            "class Tag:\n    name: str\n\nclass Doc:\n    def div(self, block: Tag.() -> None) -> None:\n        block(Tag())\n\nextension Tag:\n    @property\n    def label(self) -> str:\n        return self.name\n\ndef build(doc: Doc) -> None:\n    doc.div:\n        print(label)\n",
        );
        assert!(
            out.contains("print(_by_ext__Tag__label(_by_self))"),
            "got:\n{out}"
        );
    }

    #[test]
    fn optional_chain_receiver_calls_the_backing_function() {
        let out = transpile(
            "extension list:\n    def second(self) -> Element:\n        return self[1]\n\nxs: list[int]? = [1, 2]\nprint(xs?.second())\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("print((None if xs is None else _by_ext__list__second(xs)))"),
            "got:\n{out}"
        );
    }

    /// an accessor's body is written as a class property's is, with whatever lowers in it
    #[test]
    fn an_accessor_body_is_lowered_as_a_property_s_is() {
        let body = "        get():\n            def check(x: object) -> (x is int):\n                \
                    return True\n            return (list[(int, 1)], check(1) ?? 2)\n";
        let accessor = |construct: &str| {
            let out = transpile(
                &format!("{construct}:\n    let made: object\n{body}"),
                &Config::test_default(),
            )
            .unwrap();
            let start = out.find("def check").expect("the body is missing");
            out[start..]
                .lines()
                .map(str::trim)
                .take(3)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let of_extension = accessor("extension int");
        assert_eq!(of_extension, accessor("class A"));
        assert!(
            of_extension.contains("-> (TypeIs[int]):")
                && of_extension.contains("list[tuple[int, Literal[1]]]"),
            "{of_extension}"
        );
    }
}
