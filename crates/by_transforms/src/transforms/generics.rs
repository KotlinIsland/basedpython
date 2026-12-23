use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::rc::Rc;

use ruff_diagnostics::{Edit, Fix};
use ruff_python_ast::helpers::PROTOCOL_CLASS_MARKER;
use ruff_python_ast::visitor::{Visitor, walk_body, walk_expr, walk_stmt};
use ruff_python_ast::{
    Expr, ExprName, Stmt, StmtClassDef, StmtFunctionDef, StmtTypeAlias, TypeParam,
};
use ruff_text_size::{Ranged, TextRange, TextSize};
use ty_python_semantic::types::NameResolution;

use crate::config::Config;
use crate::transforms::ast_driver::Fragment;
use crate::transforms::callable::{
    ParameterListElements, TYPE_EXPRESSION, lower_type_expr_full, sweep_substitutions,
};
use crate::transforms::modifiers::ClassPlace;
use crate::transforms::qualified_name::{QualifiedNames, class_written_as};
use crate::transforms::quotes::WrittenQuotes;
use crate::transforms::repeated_underscore::WrittenNames;
use crate::transforms::type_expr_walker::RootKind;
use crate::type_info::TypeInfo;
use ruff_python_ast::PythonVersion;

/// Polyfills PEP 695 generic syntax (Python 3.12+) and `type` alias statements.
///
/// - `class Foo[T, S](Base):` → `class Foo(Base, Generic[_T, _S]):` + `TypeVar` defs
/// - `def f[T](x: T) -> T:` → `def f(x: T) -> T:` + `TypeVar` defs
/// - `type Alias = T` → `Alias: TypeAlias = T`
pub(crate) struct GenericPolyfill<'src> {
    source: &'src str,
    written: WrittenNames<'src>,
    /// where a bound read through the classes it stands in is written as a string
    quotes: &'src WrittenQuotes,
    types: &'src dyn TypeInfo,
    /// the name each declaration this pass writes passes its constructor
    qualified_names: &'src QualifiedNames,
    config: Config,
    edits: Vec<Fix>,
    // Imports to inject at the top of the file.
    needed_imports: ImportNeeds,
    /// the names the typing constructors this pass writes are called by
    constructors: Constructors,
    /// `TypeVar` definitions already emitted at module scope. Polyfilling each
    /// generic class/function emits its own `_T = TypeVar("_T")` line; without
    /// dedup, a module with several generics over the same name produces
    /// repeated identical declarations (and an `F811 redefinition` warning).
    emitted_typevar_defs: std::collections::HashSet<String>,
    /// how each type-parameter list in the module is lowered, and the name each polyfilled
    /// parameter is declared under
    decided: Rc<PolyfilledTypeParams>,
    /// set when a Parameters spec lowering used `Any` for a named-only field
    needed_imports_any: bool,
    /// whether a parameter list is written as a `Concatenate`
    needed_imports_concatenate: bool,
    /// how many classes and functions stand around the statement being visited
    depth: usize,
    /// `(range, rendered)` for every type expression already lowered to a fixed spelling: a
    /// symbolic fold, a synthesized type's class. One inside a statement this pass replaces
    /// wholesale is dropped unless spliced in here
    type_substitutions: Vec<(TextRange, String)>,
    /// text edits earlier passes already emitted, which a replacement of ours covering one writes
    /// out itself — see [`Self::subsume_within`]
    pending_edits: Vec<(TextRange, String)>,
    /// the lowering each of `pending_edits` makes
    pending_lowerings: Vec<Option<super::ast_driver::Lowering>>,
    /// ranges of `pending_edits` this pass wrote out; the driver leaves them out of the output
    superseded: Vec<TextRange>,
    /// template edits earlier passes already emitted, which a replacement of ours covering
    /// one writes out itself — see [`Self::carry_templates`]
    pending_templates: Vec<(TextRange, Vec<Fragment>)>,
    /// the lowering each of `pending_templates` makes
    pending_template_lowerings: Vec<Option<super::ast_driver::Lowering>>,
    /// indices into `pending_templates` of the templates this pass wrote out; the driver
    /// leaves them out of the output, as it does the superseded text edits
    carried_templates: Vec<usize>,
    /// the `TypeVar` definitions a polyfilled `class` / `def` needs, keyed on the
    /// start of the line its definition begins on
    ///
    /// these are statements, so they go through the driver's statement-insert
    /// channel rather than an ordinary text edit: that channel leads every other
    /// insertion at the same offset, which keeps a decorator another lowering
    /// writes there — the `raises` runtime guard on a top-level `def` — below
    /// them. a statement between a decorator and its `def` is not python at all
    statement_prefixes: Vec<(TextSize, String)>,
}

#[derive(Default)]
#[expect(clippy::struct_excessive_bools)]
pub(crate) struct ImportNeeds {
    typevar: bool,
    generic: bool,
    typevar_tuple: bool,
    unpack: bool,
    paramspec: bool,
    typealias_type: bool,
}

impl ImportNeeds {
    /// Build the import lines to prepend to the file.
    fn into_lines(self, constructors: &Constructors, written: WrittenNames) -> Vec<String> {
        // one line per module, in the order each is first asked for
        let mut modules: Vec<(&'static str, Vec<&'static str>)> = Vec::new();
        for (needed, constructor) in [
            (self.typevar, &constructors.type_var),
            (self.typevar_tuple, &constructors.type_var_tuple),
            (self.unpack, &constructors.unpack),
            (self.paramspec, &constructors.param_spec),
            (self.generic, &constructors.generic),
            (self.typealias_type, &constructors.type_alias_type),
        ] {
            if !needed {
                continue;
            }
            match modules
                .iter_mut()
                .find(|(module, _)| *module == constructor.module)
            {
                Some((_, names)) => names.push(constructor.name),
                None => modules.push((constructor.module, vec![constructor.name])),
            }
        }
        // `typing` ahead of `typing_extensions`, as a reader expects
        modules.sort_by_key(|(module, _)| *module != "typing");
        modules
            .into_iter()
            .map(|(module, names)| written.import_from(module, &names))
            .collect()
    }
}

/// a typing constructor the polyfill calls: the module it comes from, and the name it is
/// called by there. one the module binds is imported under a name it does not: the module's
/// own binding need not be the one the polyfill needs. `from typing import TypeVar` binds a
/// `TypeVar` that takes no `default=` below 3.13, and nothing stops a module binding `Generic`
/// to a class of its own
struct Constructor {
    module: &'static str,
    name: &'static str,
    local: String,
}

impl Constructor {
    fn new(written: WrittenNames, module: &'static str, name: &'static str) -> Self {
        Self {
            module,
            name,
            local: written.imported(module, name),
        }
    }
}

impl std::fmt::Display for Constructor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.local)
    }
}

/// the typing constructors the polyfill calls
struct Constructors {
    type_var: Constructor,
    generic: Constructor,
    type_var_tuple: Constructor,
    unpack: Constructor,
    param_spec: Constructor,
    type_alias_type: Constructor,
}

impl Constructors {
    /// `typing`'s own `TypeVar`, `ParamSpec` and `TypeVarTuple` take no `default=` below 3.13,
    /// so a module that declares one with a default calls `typing_extensions`'
    fn new(written: WrittenNames, config: &Config, decided: &PolyfilledTypeParams) -> Self {
        let with_default = |declares_default: bool| {
            if declares_default && config.min_version < PythonVersion::PY313 {
                "typing_extensions"
            } else {
                "typing"
            }
        };
        Self {
            type_var: Constructor::new(written, with_default(decided.defaults.type_var), "TypeVar"),
            generic: Constructor::new(written, "typing", "Generic"),
            type_var_tuple: Constructor::new(
                written,
                with_default(decided.defaults.type_var_tuple),
                "TypeVarTuple",
            ),
            unpack: Constructor::new(written, "typing", "Unpack"),
            param_spec: Constructor::new(
                written,
                with_default(decided.defaults.param_spec),
                "ParamSpec",
            ),
            type_alias_type: Constructor::new(written, "typing_extensions", "TypeAliasType"),
        }
    }
}

/// the pieces a polyfilled type-parameter list lowers to
struct ProcessedTypeParams {
    /// each parameter as it is written *inside a subscript* — a variadic carries
    /// its `*Ts` / `Unpack[Ts]` spelling here
    generic_args: Vec<String>,
    /// each parameter's bare mangled name, for the positions that want the
    /// `TypeVar` / `TypeVarTuple` / `ParamSpec` object itself rather than a
    /// subscript element (`TypeAliasType(..., type_params=…)`)
    param_names: Vec<String>,
    /// the `_T = TypeVar("_T")` definition lines to emit above the statement
    defs: Vec<String>,
}

impl<'src> GenericPolyfill<'src> {
    /// `pass` over a module, taking what the passes before it wrote from `ctx`
    fn new(
        pass: &GenericPolyfillPass<'src>,
        types: &'src dyn TypeInfo,
        ctx: &super::ast_driver::PassContext,
    ) -> Self {
        let config = pass.config.clone();
        let decided = Rc::clone(&pass.decided);
        let constructors = Constructors::new(pass.written, &config, &decided);
        Self {
            source: pass.source,
            written: pass.written,
            quotes: pass.quotes,
            types,
            qualified_names: pass.qualified_names,
            config,
            edits: Vec::new(),
            needed_imports: ImportNeeds::default(),
            constructors,
            emitted_typevar_defs: std::collections::HashSet::new(),
            decided,
            needed_imports_any: false,
            needed_imports_concatenate: false,
            depth: 0,
            type_substitutions: ctx.type_substitutions.clone(),
            pending_edits: ctx.text_edits.clone(),
            pending_lowerings: ctx.text_lowerings.clone(),
            superseded: Vec::new(),
            pending_templates: ctx.template_edits.clone(),
            pending_template_lowerings: ctx.template_lowerings.clone(),
            carried_templates: Vec::new(),
            statement_prefixes: Vec::new(),
        }
    }

    /// `substitutions`, the rewrites a replacement covering `range` carries, with every
    /// template edit an earlier pass made inside `range` added to them, written out: the `??`
    /// lowering's, in a polyfilled alias value, bound or default
    /// (`type A = Annotated[int, d.get(k) ?? 0]`). a template passes source through, which is
    /// written with the rewrites inside it, so the written template stands for those
    ///
    /// a template whose lowering this pass writes itself where it re-renders a type, one of
    /// [`SUBSUMED`] or of [`TYPE_EXPRESSION`], is left to that
    ///
    /// **this commits** as [`Self::subsume_within`] does: every template written here is
    /// withdrawn from the output. one quoting a span, or whose operand is not written as an
    /// expression, is not written, and the transpile is refused as having lost it
    fn carry_templates(
        &mut self,
        range: TextRange,
        mut substitutions: Vec<(TextRange, String)>,
    ) -> Vec<(TextRange, String)> {
        let copied = self.copied_within(range);
        let mut templates: Vec<(usize, &(TextRange, Vec<Fragment>))> = self
            .pending_templates
            .iter()
            .enumerate()
            .filter(|(index, (template, _))| {
                range.contains_range(*template)
                    && !self
                        .pending_template_lowerings
                        .get(*index)
                        .copied()
                        .flatten()
                        .is_some_and(|lowering| {
                            SUBSUMED.contains(&lowering) || TYPE_EXPRESSION.contains(&lowering)
                        })
            })
            .collect();
        // one inside another is written first, so the outer one carries it
        templates.sort_by_key(|(_, (template, _))| template.len());
        for (index, (template, fragments)) in templates {
            let mut written = String::new();
            let unwritable = fragments.iter().any(|fragment| match fragment {
                Fragment::Lit(text) | Fragment::Code(text) | Fragment::Function(text, _) => {
                    written.push_str(text);
                    false
                }
                Fragment::Src(span) => {
                    let edits = [substitutions.as_slice(), &copied].concat();
                    written.push_str(&sweep_substitutions(self.source, *span, &edits));
                    false
                }
                Fragment::Operand(operand) => {
                    let edits = [substitutions.as_slice(), &copied].concat();
                    let text = sweep_substitutions(self.source, operand.span(), &edits);
                    match operand.needs_parentheses(&text) {
                        Some(true) => {
                            written.push('(');
                            written.push_str(&text);
                            written.push(')');
                        }
                        Some(false) => written.push_str(&text),
                        None => return true,
                    }
                    false
                }
                // a type parameter list sits in no f-string
                Fragment::Str(value) => {
                    written.push_str(&ty_python_semantic::python_str_literal(value));
                    false
                }
                Fragment::Quote(_)
                | Fragment::Decorators { .. }
                | Fragment::Callee(_)
                | Fragment::ArgumentsAfter(_) => true,
            });
            if unwritable {
                continue;
            }
            substitutions.retain(|(inner, _)| !template.contains_range(*inner));
            substitutions.push((*template, written));
            self.carried_templates.push(index);
        }
        substitutions
    }

    /// take over every rewrite that already exists inside `range`, so that a
    /// replacement covering `range` can carry them: the symbolic folds
    /// (`Dim + 1` → `int`), the synthesized types' classes, and the text edits earlier passes
    /// queued (`unpack`'s `Unpack[…]`). without the last group a variadic inside a polyfilled
    /// `type` alias value or a type-parameter bound reaches the output in its `.by` spelling.
    /// an edit of a lowering the shared type-expression lowerer writes is left to it, like the
    /// templates of one — see [`Self::carry_templates`]
    ///
    /// **this commits**: every pending edit it returns is marked superseded, so
    /// the driver drops the original. the caller must therefore go on to emit a
    /// replacement spanning `range` — calling this to *inspect* what is inside a
    /// span would delete those edits without reinstating them
    fn subsume_within(&mut self, range: TextRange) -> Vec<(TextRange, String)> {
        let mut within: Vec<(TextRange, String)> = self
            .type_substitutions
            .iter()
            .filter(|(folded, _)| range.contains_range(*folded))
            .cloned()
            .collect();
        // a zero-width entry is an insertion — `unpack` spells `*Ts` as a
        // `Unpack[` replacement plus a `]` insertion — so it has to come along
        // too, or the subsumed rewrite arrives half-applied
        for (index, (pending, text)) in self.pending_edits.iter().enumerate() {
            if !range.contains_range(*pending) {
                continue;
            }
            self.superseded.push(*pending);
            if self.written_by_the_lowerer(index) {
                continue;
            }
            // a pending edit writing what a substitution already carries — a synthesized type
            // replaced by its class — is carried by the substitution, and superseded all the same
            if !within
                .iter()
                .any(|(seen, seen_text)| seen == pending && seen_text == text)
            {
                within.push((*pending, text.clone()));
            }
        }
        within
    }

    /// whether the pending edit at `index` is of a lowering the shared type-expression lowerer
    /// writes itself, inside whatever it writes around it. a callable type is named by the class
    /// the pass that wrote it declares
    fn written_by_the_lowerer(&self, index: usize) -> bool {
        self.pending_lowerings
            .get(index)
            .copied()
            .flatten()
            .is_some_and(|lowering| {
                lowering != super::ast_driver::Lowering::Callable
                    && TYPE_EXPRESSION.contains(&lowering)
            })
    }

    /// the edits inside `range` that [`Self::subsume_within`] leaves to the shared type-expression
    /// lowerer, which makes them only to a value it copies from the source
    fn copied_within(&self, range: TextRange) -> Vec<(TextRange, String)> {
        self.pending_edits
            .iter()
            .enumerate()
            .filter(|(index, (pending, _))| {
                range.contains_range(*pending) && self.written_by_the_lowerer(*index)
            })
            .map(|(_, edit)| edit.clone())
            .collect()
    }

    /// whether `alias` is written as a `TypeAliasType`, rather than kept as a `type` statement
    fn replaces_alias(&self, alias: &StmtTypeAlias) -> bool {
        match &alias.type_params {
            Some(tp) => self.decided.declared(tp).is_some(),
            None => !is_native(&self.config, &[]),
        }
    }

    /// Skip `TypeVar` declarations already written into the suite being visited. a name is
    /// bound in one suite only, so a definition seen before was written into this one
    fn dedupe_defs(&mut self, defs: &[String], indent: &str) -> String {
        use std::fmt::Write as _;
        let mut prefix = String::new();
        for d in defs {
            if self.emitted_typevar_defs.insert(d.clone()) {
                let _ = writeln!(prefix, "{indent}{d}");
            }
        }
        prefix
    }

    fn src(&self, range: TextRange) -> &str {
        &self.source[usize::from(range.start())..usize::from(range.end())]
    }

    /// whether `class` carries the synthetic [`PROTOCOL_CLASS_MARKER`] the parser
    /// emits for a `protocol P:` declaration
    fn has_protocol_marker(&self, class: &StmtClassDef) -> bool {
        class.decorator_list.iter().any(|dec| {
            super::source_util::is_synthetic_decorator(self.source, dec)
                && matches!(
                    &dec.expression,
                    Expr::Name(name) if name.id.as_str() == PROTOCOL_CLASS_MARKER
                )
        })
    }

    fn line_start_of(&self, pos: TextSize) -> (TextSize, &str) {
        let start = super::source_util::line_start(self.source, pos);
        let indent = super::source_util::line_indent(self.source, pos);
        (start, indent)
    }

    /// `expr`, a type this pass writes in place of its source, as python spells it, carrying
    /// whatever the lowerings inside it wrote
    ///
    /// this commits as [`Self::subsume_within`] does: the caller writes the result over the
    /// span of `expr`
    fn lowered_type(&mut self, expr: &Expr) -> String {
        self.lowered_type_reading(expr, &[])
    }

    /// [`Self::lowered_type`], with each name of `reads` written in place of its source
    fn lowered_type_reading(&mut self, expr: &Expr, reads: &[(TextRange, String)]) -> String {
        let mut substitutions = self.subsume_within(expr.range());
        // what another lowering wrote of a type around a name read here is written by the
        // lowerer instead, with the name read as it is here, wherever the lowerer writes that
        // type itself: not a class of its own, hoisted with its names in strings, nor a type
        // only the checker's answer spells
        substitutions.retain(|(range, _)| {
            !reads
                .iter()
                .any(|(read, _)| range.contains_range(*read) && range != read)
                || self.written_only_as_substituted(expr, *range)
        });
        substitutions.extend(reads.iter().cloned());
        lower_type_expr_full(
            self.source,
            self.written,
            self.quotes,
            self.types,
            expr,
            &self.carry_templates(expr.range(), substitutions),
            &self.copied_within(expr.range()),
            &self.config,
            RootKind::Evaluated,
        )
        .unwrap_or_else(|| self.src(expr.range()).to_owned())
    }

    /// whether the type at `range` in `expr` is written only as what another lowering wrote of
    /// it: a class of its own, which a typed dict literal, an anonymous named tuple type, an
    /// inline protocol and a callable type `Callable` cannot spell are hoisted to, or a type
    /// only the checker's answer spells, a `type def` applied or an attribute type
    fn written_only_as_substituted(&self, expr: &Expr, range: TextRange) -> bool {
        let Some(node) = expression_at(expr, range) else {
            return true;
        };
        match node {
            Expr::Dict(_) | Expr::ProtocolType(_) => true,
            Expr::Tuple(tuple) => tuple.is_anon_named_tuple,
            Expr::CallableType(callable) => super::callable::is_hoisted(callable, Some(self.types)),
            _ => self.types.is_type_fn_application(node) || self.types.is_attribute_type(node),
        }
    }

    /// the `default=` argument of a `ParamSpec`: a list of types, `...`, or another parameter
    /// specification
    fn param_spec_default(&mut self, default: &Expr) -> String {
        match default {
            // the parameters `dynamic` leaves unchecked are python's `...`
            default if self.types.is_any(default) => "...".to_owned(),
            Expr::Tuple(tuple) if tuple.parenthesized => self.parameter_shape_list(tuple),
            Expr::List(list) => {
                let elements: Vec<String> = list
                    .elts
                    .iter()
                    .map(|element| self.lowered_type(element))
                    .collect();
                format!("[{}]", elements.join(", "))
            }
            other => self.lowered_type(other),
        }
    }

    /// write the declaration of a `ParamSpec` bound to `mangled` and named `qualified`, with
    /// `default` as its `default=` argument
    fn declare_param_spec(
        &mut self,
        mangled: &str,
        qualified: &str,
        default: Option<String>,
        defs: &mut Vec<String>,
    ) {
        let arguments = default
            .map(|default| format!(", default={default}"))
            .unwrap_or_default();
        defs.push(format!(
            "{mangled} = {}(\"{qualified}\"{arguments})",
            self.constructors.param_spec
        ));
        self.needed_imports.paramspec = true;
    }

    /// lower `params`, each declared under the name at the same position in `names`, ahead of
    /// the statement starting at `anchor`. `qualified` is what each class-level name their
    /// bounds and defaults read is written as
    fn process_type_params(
        &mut self,
        params: &[TypeParam],
        names: &[String],
        anchor: TextSize,
        qualified: &[(TextRange, String)],
    ) -> ProcessedTypeParams {
        self.process_type_params_quoting(params, names, anchor, qualified, false)
    }

    /// [`Self::process_type_params`], with each bound and default quoted where `quoted`
    fn process_type_params_quoting(
        &mut self,
        params: &[TypeParam],
        names: &[String],
        anchor: TextSize,
        qualified: &[(TextRange, String)],
        quoted: bool,
    ) -> ProcessedTypeParams {
        let mut generic_args: Vec<String> = Vec::new();
        let mut param_names: Vec<String> = Vec::new();
        let mut defs: Vec<String> = Vec::new();

        for (param, mangled) in params.iter().zip(names) {
            let mangled = mangled.clone();
            let name_arg = self.qualified_names.qualify(anchor, &mangled);
            match param {
                TypeParam::TypeVar(tv) => {
                    // top-parameters bound → emit a ParamSpec rather than a TypeVar
                    // so the polyfilled output behaves like `**T` at runtime
                    if let Some(bound) = &tv.bound
                        && is_parameters_bound(bound)
                    {
                        let default = tv
                            .default
                            .as_deref()
                            .map(|default| self.param_spec_default(default));
                        self.declare_param_spec(&mangled, &name_arg, default, &mut defs);
                        param_names.push(mangled.clone());
                        generic_args.push(mangled);
                        continue;
                    }

                    let mut extra_args: Vec<String> = Vec::new();

                    if let Some(bound) = &tv.bound {
                        // the type mapping `T in (int, str)` → positional `TypeVar` args.
                        // Everything else, including tuple bounds, → bound=.
                        // In basedpython, `T: (int, str)` means bound=(int, str), not
                        // positional constraints — the mapping is written with `in`
                        if tv.is_type_mapping {
                            let members: Vec<String> = match bound.as_ref() {
                                Expr::Tuple(t) if t.parenthesized => t
                                    .elts
                                    .iter()
                                    .map(|member| self.evaluated_ahead(member, qualified, quoted))
                                    .collect(),
                                other => vec![self.evaluated_ahead(other, qualified, quoted)],
                            };
                            let inner = members.join(", ");
                            if !inner.is_empty() {
                                extra_args.push(inner);
                            }
                        } else {
                            let bound = self.evaluated_ahead(bound, qualified, quoted);
                            extra_args.push(format!("bound={bound}"));
                        }
                    }

                    if let Some(default) = &tv.default {
                        let default = self.evaluated_ahead(default, qualified, quoted);
                        extra_args.push(format!("default={default}"));
                    }

                    // basedpython variance keywords: forward `out`/`in`/`in out`
                    // into the legacy `TypeVar(..., covariant=, contravariant=)`
                    // call so pre-3.12 polyfilled output preserves variance
                    match tv.variance {
                        Some(ruff_python_ast::Variance::Covariant) => {
                            extra_args.push("covariant=True".to_owned());
                        }
                        Some(ruff_python_ast::Variance::Contravariant) => {
                            extra_args.push("contravariant=True".to_owned());
                        }
                        Some(ruff_python_ast::Variance::Invariant) => {
                            // `in out` is explicit invariance. legacy
                            // `TypeVar(...)` with no variance args is already
                            // invariant, so emit nothing
                        }
                        None => {}
                    }

                    let mut args: Vec<String> = vec![format!("\"{name_arg}\"")];
                    args.extend(extra_args);
                    let def = format!(
                        "{mangled} = {}({})",
                        self.constructors.type_var,
                        args.join(", ")
                    );

                    self.needed_imports.typevar = true;
                    param_names.push(mangled.clone());
                    generic_args.push(mangled);
                    defs.push(def);
                }

                TypeParam::TypeVarTuple(tvt) => {
                    // a keyword argument cannot be starred, so the default `*tuple[int, str]`
                    // is passed as `Unpack[tuple[int, str]]`, the spelling the call accepts
                    let default = tvt.default.as_deref().map(|default| {
                        let unpacked = match default {
                            Expr::Starred(starred) => starred.value.as_ref(),
                            other => other,
                        };
                        let rendered = self.lowered_type(unpacked);
                        if matches!(default, Expr::Starred(_)) {
                            self.needed_imports.unpack = true;
                            format!("{}[{rendered}]", self.constructors.unpack)
                        } else {
                            rendered
                        }
                    });
                    let arguments = default
                        .map(|default| format!(", default={default}"))
                        .unwrap_or_default();
                    defs.push(format!(
                        "{mangled} = {}(\"{name_arg}\"{arguments})",
                        self.constructors.type_var_tuple
                    ));
                    self.needed_imports.typevar_tuple = true;
                    self.needed_imports.unpack = true;
                    // star-in-subscript (`Generic[*T]`) is only valid syntax
                    // on Python 3.11+; below that, emit the equivalent
                    // `Unpack[T]` form so the polyfilled output parses
                    let arg = if self.config.min_version >= PythonVersion::PY311 {
                        format!("*{mangled}")
                    } else {
                        format!("{}[{mangled}]", self.constructors.unpack)
                    };
                    param_names.push(mangled);
                    generic_args.push(arg);
                }

                TypeParam::ParamSpec(ps) => {
                    let default = ps
                        .default
                        .as_deref()
                        .map(|default| self.param_spec_default(default));
                    self.declare_param_spec(&mangled, &name_arg, default, &mut defs);
                    param_names.push(mangled.clone());
                    generic_args.push(mangled);
                }
            }
        }

        ProcessedTypeParams {
            generic_args,
            param_names,
            defs,
        }
    }

    /// `expr`, a bound, constraint or default, as the declaration written ahead of the generic
    /// passes it, reading each class-level name of `qualified` through its class. it is a string,
    /// which `TypeVar` keeps as a forward reference, where `quoted`, and where it reads a name
    /// python has not bound there: one of `qualified`, as the class does not exist yet, or a
    /// forward reference, as `A` in `class A: def f[T: A](self, t: T): ...`, which python 3.12
    /// evaluates only when it is asked for
    fn evaluated_ahead(
        &mut self,
        expr: &Expr,
        qualified: &[(TextRange, String)],
        quoted: bool,
    ) -> String {
        let reads: Vec<(TextRange, String)> = qualified
            .iter()
            .filter(|(range, _)| expr.range().contains_range(*range))
            .cloned()
            .collect();
        let lowered = self.lowered_type_reading(expr, &reads);
        let unbound = !reads.is_empty()
            || names_read(expr)
                .into_iter()
                .any(|name| self.decided.unbound.contains(&name.range));
        if quoted || unbound {
            self.quotes.quote(&lowered)
        } else {
            lowered
        }
    }

    /// For 3.12+ pass-through, rewrite the type mapping `T in (int, str)` as
    /// `T: (int, str)`, which is how python spells the same constraint set.
    ///
    /// Also rewrites `.by` tuple bounds `T: (int, str)` → `T: tuple[int, str]`
    /// because Python 3.12+ treats `T: (int, str)` as positional constraints,
    /// not a tuple bound.
    fn lower_type_param_bounds(&mut self, params: &[TypeParam]) {
        for param in params {
            if let TypeParam::TypeVar(tv) = param {
                if let Some(bound) = &tv.bound {
                    // top-parameters bound → `**T` (PEP 695 paramspec syntax)
                    if is_parameters_bound(bound) {
                        let name = tv.name.id.as_str();
                        let default = tv
                            .default
                            .as_deref()
                            .map(|default| format!(" = {}", self.param_spec_default(default)))
                            .unwrap_or_default();
                        self.edits.push(Fix::safe_edit(Edit::range_replacement(
                            format!("**{name}{default}"),
                            param.range(),
                        )));
                        continue;
                    }
                    if tv.is_type_mapping {
                        // the ` in ` between the name and the mapping becomes python's `: `
                        let edit_range =
                            TextRange::new(tv.name.range().end(), bound.range().start());
                        self.edits.push(Fix::safe_edit(Edit::range_replacement(
                            ": ".to_owned(),
                            edit_range,
                        )));
                    } else if !self.config.is_python
                        && let Expr::Tuple(t) = bound.as_ref()
                        && t.parenthesized
                        && !t.is_anon_named_tuple
                    {
                        // .by: T: (int, str) is a tuple bound, but Python 3.12+
                        // interprets (int, str) as positional constraints
                        let replacement = self.lowered_type(bound);
                        self.edits.push(Fix::safe_edit(Edit::range_replacement(
                            replacement,
                            bound.range(),
                        )));
                    }
                }
            }
        }
    }

    fn process_class(&mut self, class: &StmtClassDef) {
        let Some(tp) = &class.type_params else {
            return;
        };
        // a `protocol P[T]:` with no explicit bases defers its `Protocol` base to
        // this pass, which owns the base list for a type-param class (modifiers
        // skips it to avoid two competing base-parens around the type params)
        let deferred_protocol = class.arguments.is_none() && self.has_protocol_marker(class);
        let Some((names, anchor)) = self.decided.declared(tp) else {
            self.lower_type_param_bounds(&tp.type_params);
            if deferred_protocol {
                // keep the native `[T]`, append the base after it: `[T](Protocol)`
                self.edits.push(Fix::safe_edit(Edit::insertion(
                    format!(
                        "({})",
                        super::protocol_base::ProtocolBase::of(&self.config).name(self.written)
                    ),
                    tp.range().end(),
                )));
            }
            return;
        };

        let decided = Rc::clone(&self.decided);
        let ProcessedTypeParams {
            generic_args, defs, ..
        } = self.process_type_params(&tp.type_params, &names, anchor, decided.qualified(tp));
        let generic_str = format!("{}[{}]", self.constructors.generic, generic_args.join(", "));
        self.needed_imports.generic = true;

        // Modify or add base classes.
        if let Some(args) = &class.arguments {
            if args.args.is_empty() && args.keywords.is_empty() {
                // empty `()` → replace with `(Generic[_T])`; 2-char range, safe
                self.edits.push(Fix::safe_edit(Edit::range_replacement(
                    format!("({generic_str})"),
                    args.range(),
                )));
            } else if let Some(first_keyword) = args.keywords.first() {
                // `Generic[_T]` is a positional base, so it has to precede any
                // keyword (e.g. `metaclass=`). insert it just before the first
                // keyword rather than before the closing `)`
                self.edits.push(Fix::safe_edit(Edit::insertion(
                    format!("{generic_str}, "),
                    first_keyword.range().start(),
                )));
            } else {
                // insert `, Generic[_T]` before the closing `)` as a zero-width
                // edit so it doesn't subsume any edits on the base expressions
                let rparen = args.range().end() - TextSize::from(1);
                self.edits.push(Fix::safe_edit(Edit::insertion(
                    format!(", {generic_str}"),
                    rparen,
                )));
            }
            self.edits
                .push(Fix::safe_edit(Edit::range_deletion(tp.range())));
        } else if deferred_protocol {
            // the marker protocol's base goes in the same parens as `Generic`,
            // positional and before it: `(Protocol, Generic[_T])`
            self.edits.push(Fix::safe_edit(Edit::range_replacement(
                format!(
                    "({}, {generic_str})",
                    super::protocol_base::ProtocolBase::of(&self.config).name(self.written)
                ),
                tp.range(),
            )));
        } else {
            self.edits.push(Fix::safe_edit(Edit::range_replacement(
                format!("({generic_str})"),
                tp.range(),
            )));
        }

        // Insert TypeVar definitions before the statement they are declared ahead of.
        let (line_start, indent) = self.line_start_of(anchor);
        let indent = indent.to_owned();
        let prefix = self.dedupe_defs(&defs, &indent);
        if !prefix.is_empty() {
            self.statement_prefixes.push((line_start, prefix));
        }
    }

    fn process_function(&mut self, func: &StmtFunctionDef) {
        let Some(tp) = &func.type_params else {
            return;
        };
        // basedpython: a `type def` is erased by its own pass, so polyfilling its
        // type parameters would leave an orphan `TypeVar` behind
        if ruff_python_ast::helpers::is_type_def(func) {
            return;
        }
        let Some((names, anchor)) = self.decided.declared(tp) else {
            self.lower_type_param_bounds(&tp.type_params);
            return;
        };

        let decided = Rc::clone(&self.decided);
        let ProcessedTypeParams { defs, .. } =
            self.process_type_params(&tp.type_params, &names, anchor, decided.qualified(tp));

        // the annotation of a `some T` parameter is a read of the type parameter it declares
        for (param, name) in tp.type_params.iter().zip(&names) {
            if let Some(hole) = some_hole(param) {
                self.edits
                    .push(Fix::safe_edit(Edit::range_replacement(name.clone(), hole)));
            }
        }

        // Remove `[T, ...]` from the function signature. a list of holes alone is the
        // parser's, and there are no brackets in the source to remove: its range is the
        // parameter list's
        if !tp.type_params.iter().all(is_some_hole) {
            self.edits
                .push(Fix::safe_edit(Edit::range_deletion(tp.range())));
        }

        // Insert TypeVar definitions before the statement they are declared ahead of.
        let (line_start, indent) = self.line_start_of(anchor);
        let indent = indent.to_owned();
        let prefix = self.dedupe_defs(&defs, &indent);
        if !prefix.is_empty() {
            self.statement_prefixes.push((line_start, prefix));
        }
    }

    /// basedpython: declares the `TypeVar`s of a generic callable type, `[T](t: T) -> T`, whose
    /// list is lowered. the callable itself is written as a protocol by the callable lowering,
    /// which reads each parameter by the name declared here; a list kept as native syntax is
    /// written on that protocol's `__call__`, so there is nothing to declare
    fn process_callable_type(&mut self, callable: &ruff_python_ast::ExprCallableType) {
        let Some((defs, anchor)) = self.callable_type_defs(callable) else {
            return;
        };
        let (line_start, indent) = self.line_start_of(anchor);
        let indent = indent.to_owned();
        let prefix = self.dedupe_defs(&defs, &indent);
        if !prefix.is_empty() {
            self.statement_prefixes.push((line_start, prefix));
        }
    }

    /// the `TypeVar` declarations of a generic callable type's list, `[T](t: T) -> T`, where the
    /// list is lowered, and where the declarations are written ahead of
    fn callable_type_defs(
        &mut self,
        callable: &ruff_python_ast::ExprCallableType,
    ) -> Option<(Vec<String>, TextSize)> {
        let tp = callable.type_params()?;
        let (names, anchor) = self.decided.declared(tp)?;
        let decided = Rc::clone(&self.decided);
        // each bound and default is quoted, as the list kept as native syntax quotes them: the
        // declarations are written at module scope, for the protocol there, where a bound
        // naming a type parameter of a class's alias, `type Inner[U] = [T: U](t: T) -> T`, is
        // not yet bound
        let ProcessedTypeParams { defs, .. } = self.process_type_params_quoting(
            &tp.type_params,
            &names,
            anchor,
            decided.qualified(tp),
            true,
        );
        Some((defs, anchor))
    }

    /// `alias`, with `value_defs` the declarations of the generic callable types in its value,
    /// which a replaced alias writes after its own, since a bound in them may name one of its
    /// parameters: `type Bounded[U] = [T: U](t: T) -> T`
    fn process_type_alias(&mut self, alias: &StmtTypeAlias, value_defs: &[String]) {
        // `type Point = tuple[float, float]`
        //   → `Point = TypeAliasType("Point", tuple[float, float])`
        if !self.replaces_alias(alias) {
            if let Some(tp) = &alias.type_params {
                self.lower_type_param_bounds(&tp.type_params);
            }
            return;
        }
        let declared = alias
            .type_params
            .as_deref()
            .and_then(|tp| self.decided.declared(tp));

        // this replacement subsumes `modifiers`' `private ` deletion and the
        // rename of the definition site, so the private name has to be applied
        // here instead: a module's own symbol as the module renames it, and a
        // class's own member as the class body spells it. any other alias keeps
        // its name, as the native `type` statement of a class body does
        let class_member_name = match alias.name.as_ref() {
            Expr::Name(name) => self.types.class_body_member_name(name),
            _ => None,
        };
        let name_src = if let Some(renamed) = class_member_name {
            renamed
        } else if alias.is_private && self.depth == 0 {
            self.written.module_private(self.src(alias.name.range()))
        } else {
            self.src(alias.name.range()).to_owned()
        };
        let name_arg = self.qualified_names.qualify(alias.start(), &name_src);
        let raw_value_src = self.src(alias.value.range()).to_owned();

        let (type_params_arg, defs) = if let Some(tp) = &alias.type_params
            && let Some((names, anchor)) = declared
        {
            let decided = Rc::clone(&self.decided);
            let ProcessedTypeParams {
                param_names,
                defs: type_defs,
                ..
            } = self.process_type_params(&tp.type_params, &names, anchor, decided.qualified(tp));

            // `type_params=` wants each parameter object itself, so a variadic
            // goes in bare — neither the `*_Ts` nor the `Unpack[_Ts]` spelling
            // a subscript would use is accepted there
            let trailing = if param_names.len() == 1 { "," } else { "" };
            let tps = format!(", type_params=({}{})", param_names.join(", "), trailing);

            (tps, type_defs)
        } else {
            (String::new(), Vec::new())
        };
        let defs: Vec<String> = defs.into_iter().chain(value_defs.iter().cloned()).collect();

        // basedpython: a match type has no value expression — `alias.value` is the subject
        // its `case` blocks are matched against. the checker resolves every application, so
        // the runtime alias stands for "whatever it worked out", the same `object` the
        // dedicated pass writes on the native path
        if !alias.cases.is_empty() {
            self.needed_imports.typealias_type = true;
            let (_line_start, indent) = self.line_start_of(alias.range().start());
            let indent = indent.to_owned();
            let mut replacement = self.dedupe_defs(&defs, &indent);
            let _ = write!(
                replacement,
                "{indent}{name_src} = {}(\"{name_arg}\", {}{type_params_arg})",
                self.constructors.type_alias_type,
                self.written.builtin("object")
            );
            self.edits.push(Fix::safe_edit(Edit::range_replacement(
                at_statement_start(&replacement, &indent),
                alias.range(),
            )));
            return;
        }

        // everything that rewrites part of the value has to be spliced here: our
        // `alias.range()` edit subsumes the value, so an edit another pass emitted
        // on it alone is dropped
        let folded = self.subsume_within(alias.value.range());
        let substitutions = self.carry_templates(alias.value.range(), folded);

        let value_src = lower_type_expr_full(
            self.source,
            self.written,
            self.quotes,
            self.types,
            &alias.value,
            &substitutions,
            &self.copied_within(alias.value.range()),
            &self.config,
            RootKind::AliasValue,
        )
        .unwrap_or(raw_value_src);

        self.needed_imports.typealias_type = true;

        let (_line_start, indent) = self.line_start_of(alias.range().start());
        let indent = indent.to_owned();

        let mut replacement = self.dedupe_defs(&defs, &indent);
        let _ = write!(
            replacement,
            "{indent}{name_src} = {}(\"{name_arg}\", {value_src}{type_params_arg})",
            self.constructors.type_alias_type
        );

        self.edits.push(Fix::safe_edit(Edit::range_replacement(
            at_statement_start(&replacement, &indent),
            alias.range(),
        )));
    }
}

/// `lines`, each written with the statement's `indent`, as a replacement for a statement:
/// its range starts after the indent the source already wrote, so the first line leaves
/// its own out
fn at_statement_start(lines: &str, indent: &str) -> String {
    lines.strip_prefix(indent).unwrap_or(lines).to_owned()
}

impl GenericPolyfill<'_> {
    /// a parameter list written as a tuple (`(int, name: str)`) as the list a `ParamSpec` is
    /// specialized by or defaults to at runtime
    fn parameter_shape_list(&mut self, parameters: &ruff_python_ast::ExprTuple) -> String {
        let elements = ParameterListElements::of(parameters, self.types);
        let texts = elements
            .types
            .iter()
            .map(|ty| match ty {
                Some(ty) => self.lowered_type(ty),
                None => {
                    self.needed_imports_any = true;
                    self.written.imported("typing", "Any")
                }
            })
            .collect::<Vec<_>>();
        self.needed_imports_concatenate |= elements.is_open;
        elements.written(&texts, self.written)
    }
}

impl<'ast> Visitor<'ast> for GenericPolyfill<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        match stmt {
            Stmt::ClassDef(class) => self.process_class(class),
            Stmt::FunctionDef(func) => self.process_function(func),
            Stmt::TypeAlias(alias) => {
                // the alias's replacement writes its value, so nothing else in it is lowered
                // here. a generic callable type in the value declares its own list: in the
                // replacement of an alias at module scope, after the alias's own, and otherwise
                // where the list was decided to be declared. the protocol the callable is
                // written as is a module-scope class, which reads a list declared in a class or
                // function body around the alias from nowhere
                let callables = callable_types_in(&alias.value);
                if self.replaces_alias(alias) && self.depth == 0 {
                    let value_defs: Vec<String> = callables
                        .into_iter()
                        .filter_map(|callable| self.callable_type_defs(callable))
                        .flat_map(|(defs, _)| defs)
                        .collect();
                    self.process_type_alias(alias, &value_defs);
                } else {
                    self.process_type_alias(alias, &[]);
                    for callable in callables {
                        self.process_callable_type(callable);
                    }
                }
                return;
            }
            _ => {}
        }
        let opens_scope = matches!(stmt, Stmt::ClassDef(_) | Stmt::FunctionDef(_));
        self.depth += usize::from(opens_scope);
        walk_stmt(self, stmt);
        self.depth -= usize::from(opens_scope);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::CallableType(callable) = expr {
            self.process_callable_type(callable);
        }
        walk_expr(self, expr);
    }
}

/// every generic callable type in `expr`, `[T](t: T) -> T`, outermost first
fn callable_types_in(expr: &Expr) -> Vec<&ruff_python_ast::ExprCallableType> {
    struct Collect<'ast> {
        found: Vec<&'ast ruff_python_ast::ExprCallableType>,
    }
    impl<'ast> Visitor<'ast> for Collect<'ast> {
        fn visit_expr(&mut self, expr: &'ast Expr) {
            if let Expr::CallableType(callable) = expr
                && callable.type_params().is_some()
            {
                self.found.push(callable);
            }
            walk_expr(self, expr);
        }
    }
    let mut collect = Collect { found: Vec::new() };
    collect.visit_expr(expr);
    collect.found
}

/// basedpython spells a `ParamSpec` as a type variable bound by the top parameters form
/// `(*: *, **: *)` — the parameter list every other parameter list is a subtype of
fn is_parameters_bound(bound: &Expr) -> bool {
    ruff_python_ast::helpers::is_top_parameters_form(bound)
}

/// the name the polyfill first tries for the `TypeVar` a type parameter named `name` is
/// declared as: `_T` for `T`, spelled so that the module spells it nowhere. the definition is
/// written into the scope the generic stands in, where a name the module binds would be
/// overwritten by it
fn polyfilled_name(written: WrittenNames, name: &str) -> String {
    if name.starts_with('_') {
        written.fresh(name)
    } else {
        written.fresh(&format!("_{name}"))
    }
}

/// whether the target keeps the type-parameter list `params` as native syntax: pep 695 lists
/// need 3.12, and a pep 696 default (`[T = int]`) 3.13. a defaulted list on a 3.12 target is
/// polyfilled exactly as below 3.12
fn is_native(config: &Config, params: &[TypeParam]) -> bool {
    is_native_at(config.min_version, params)
}

/// whether a list of `params` is written as native syntax on a `min_version` target: pep 695's
/// from python 3.12, and pep 696's defaults from 3.13
pub(crate) fn is_native_at(min_version: PythonVersion, params: &[TypeParam]) -> bool {
    let required = if params.iter().any(|p| p.default().is_some()) {
        PythonVersion::PY313
    } else {
        PythonVersion::PY312
    };
    min_version >= required
}

/// basedpython: the span of the `T` of the `some T` that declares `param`, which the parameter's
/// annotation, a read of `param`, has too
///
/// the source writes such a type parameter nowhere in the list, so native syntax has no place
/// for it, and it is always declared as a `TypeVar`
pub(crate) fn some_hole(param: &TypeParam) -> Option<TextRange> {
    match param {
        TypeParam::TypeVar(tv) if tv.is_some_hole => tv.bound.as_deref().map(Ranged::range),
        _ => None,
    }
}

fn is_some_hole(param: &TypeParam) -> bool {
    matches!(param, TypeParam::TypeVar(tv) if tv.is_some_hole)
}

/// the polyfill's decision for every type-parameter list in a module: whether it is lowered,
/// and the name the `TypeVar`, `ParamSpec` or `TypeVarTuple` each parameter of a lowered list
/// is declared under
///
/// a lowering that moves a type out of its generic — an inline protocol or an anonymous named
/// tuple hoisted to module scope — has to name the variable the polyfill declared, so it reads
/// this rather than working the name out again
#[derive(Default)]
pub(crate) struct PolyfilledTypeParams {
    /// how each lowered list is declared, keyed on the list's range
    lists: HashMap<TextRange, Declared>,
    /// for each list kept as native syntax whose generic module scope reaches by a path of
    /// names, the expression that reaches each parameter from module scope:
    /// `B.__type_params__[0]` for the `T` of `class B[T]`
    native: HashMap<TextRange, HashMap<String, String>>,
    /// every name a parameter of one of these lists is written with
    source_names: HashSet<String>,
    /// which kinds of declaration a lowered list gives a default
    defaults: Defaults,
    /// see [`Decider::unbound`]
    unbound: HashSet<TextRange>,
}

/// each read of a class-level name, with the path that reaches it from module scope
type QualifiedReads = Vec<(TextRange, String)>;

/// how the polyfill declares one type-parameter list
struct Declared {
    /// the name each parameter is declared under, in order
    names: Vec<String>,
    /// the name each parameter is written with, with the name it is declared under
    written: HashMap<String, String>,
    /// the statement the declarations are written ahead of, in its suite: the outermost `class`
    /// or `def` around the generic that stands at module scope, or the generic itself when
    /// something it declares reads a name only a scope inside that statement binds
    ///
    /// at module scope a declaration is a global, which is where everything that reads it
    /// looks: `typing.get_type_hints` resolves a method's annotations in the module's
    /// namespace, and a method's body cannot see its class's. one written in a class body
    /// reaches neither
    ///
    /// a bound that reads a name of the class around the generic moves out with it, and
    /// reads the name through the class
    anchor: TextSize,
    /// each read of a class-level name in a bound, constraint or default, with the path that
    /// reaches it from where the declarations are written: `Inner` in `class C` is `C.Inner`.
    /// the class does not exist yet where they are written, so what reads one of these is
    /// written as a string, which `TypeVar` keeps as a forward reference
    qualified: QualifiedReads,
}

/// which kinds of type parameter the polyfill declares with a default somewhere in a module
#[derive(Default, Clone, Copy)]
struct Defaults {
    type_var: bool,
    param_spec: bool,
    type_var_tuple: bool,
}

impl PolyfilledTypeParams {
    /// decide every list in `stmts`, the module `source` parses to, where `visibility` are the
    /// renames a visibility keyword asks for
    pub(crate) fn decide(
        source: &str,
        written: WrittenNames,
        types: &dyn TypeInfo,
        stmts: &[Stmt],
        config: &Config,
        visibility: &[(TextRange, String)],
    ) -> Self {
        let mut decider = Decider {
            source,
            visibility,
            written,
            types,
            config,
            lists: HashMap::new(),
            native: HashMap::new(),
            defaults: Defaults::default(),
            signatures: HashMap::new(),
            suite: Suite::Module,
            scopes: Vec::new(),
            local_lists: Vec::new(),
            module_statement: None,
            bound: HashSet::new(),
            unbound: HashSet::new(),
        };
        for stmt in stmts {
            decider.visit_stmt(stmt);
            // what a compound statement binds, it may not have bound on every path
            if !matches!(
                stmt,
                Stmt::If(_)
                    | Stmt::For(_)
                    | Stmt::While(_)
                    | Stmt::With(_)
                    | Stmt::Try(_)
                    | Stmt::Match(_)
            ) {
                decider.bound.extend(bound_names(stmt));
            }
            if let Stmt::Delete(delete) = stmt {
                for name in delete.targets.iter().flat_map(names_read) {
                    decider.bound.remove(name.id.as_str());
                }
            }
        }
        let source_names = decider
            .lists
            .values()
            .flat_map(|declared| declared.written.keys())
            .chain(decider.native.values().flat_map(HashMap::keys))
            .cloned()
            .collect();
        Self {
            lists: decider.lists,
            native: decider.native,
            source_names,
            defaults: decider.defaults,
            unbound: decider.unbound,
        }
    }

    /// whether a parameter of any of these lists is written `name`
    pub(crate) fn declares(&self, name: &str) -> bool {
        self.source_names.contains(name)
    }

    /// every name a parameter of a lowered list is declared under
    pub(crate) fn declared_names(&self) -> impl Iterator<Item = &str> {
        self.lists
            .values()
            .flat_map(|declared| declared.names.iter().map(String::as_str))
    }

    /// what each parameter of each lowered list is declared as, by the list's range
    pub(crate) fn lists(&self) -> impl Iterator<Item = (TextRange, HashMap<String, String>)> + '_ {
        self.lists
            .iter()
            .map(|(list, declared)| (*list, declared.written.clone()))
    }

    /// what each parameter of each list that module scope reaches is read as from there, by the
    /// list's range
    pub(crate) fn hoisted_lists(
        &self,
    ) -> impl Iterator<Item = (TextRange, HashMap<String, String>)> + '_ {
        self.lists().chain(
            self.native
                .iter()
                .map(|(list, reads)| (*list, reads.clone())),
        )
    }

    /// the name the parameter written `name` of the list at `list` is declared under, or `None`
    /// when the list is kept as native syntax
    pub(crate) fn name_in(&self, list: TextRange, name: &str) -> Option<&str> {
        self.lists.get(&list)?.written.get(name).map(String::as_str)
    }

    /// what the parameter written `name` of the list at `list` is written as in a type hoisted to
    /// module scope out of its generic — an inline protocol, an anonymous named tuple: the
    /// polyfill's name for it, or for a list kept as native syntax, the parameter read off its
    /// generic. `None` when the generic is not reached from module scope by a path of names — one
    /// local to a function, or renamed or replaced by a decorator
    pub(crate) fn hoisted_name_in(&self, list: TextRange, name: &str) -> Option<&str> {
        self.name_in(list, name)
            .or_else(|| self.native.get(&list)?.get(name).map(String::as_str))
    }

    /// the name each of `type_params` is declared under, in order, and the start of the
    /// statement the declarations are written ahead of, or `None` when the list is kept as
    /// native syntax
    fn declared(
        &self,
        type_params: &ruff_python_ast::TypeParams,
    ) -> Option<(Vec<String>, TextSize)> {
        self.lists
            .get(&type_params.range())
            .map(|declared| (declared.names.clone(), declared.anchor))
    }

    /// each read of a class-level name the declarations of `type_params` make through its class
    fn qualified(&self, type_params: &ruff_python_ast::TypeParams) -> &[(TextRange, String)] {
        self.lists
            .get(&type_params.range())
            .map_or(&[], |declared| declared.qualified.as_slice())
    }
}

/// the statement list a definition the polyfill writes lands in, told apart by where its
/// first statement starts
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Suite {
    Module,
    Nested(TextSize),
}

/// walks a module in the order the polyfill writes its definitions, naming each parameter
struct Decider<'a> {
    source: &'a str,
    /// see [`PolyfilledTypeParams::decide`]
    visibility: &'a [(TextRange, String)],
    written: WrittenNames<'a>,
    types: &'a dyn TypeInfo,
    config: &'a Config,
    lists: HashMap<TextRange, Declared>,
    /// see [`PolyfilledTypeParams::native`]
    native: HashMap<TextRange, HashMap<String, String>>,
    defaults: Defaults,
    /// each name a definition binds, with what the definition declares and the suite it is
    /// written into. a name is only ever bound in one suite: a definition written into a class
    /// body is not visible to a function the module declares later, and one written into an
    /// `if` does not run when the `if` does not
    signatures: HashMap<String, (String, Suite)>,
    /// the suite the statement being visited stands in
    suite: Suite,
    /// each scope around the statement being visited, outermost first: a class body, or a
    /// function's parameters and body. the module is none of them
    scopes: Vec<Scope>,
    /// the type-parameter lists in scope declared inside one of `scopes` rather than at module
    /// scope
    local_lists: Vec<TextRange>,
    /// the start of the outermost statement around the one being visited that stands at
    /// module scope, and the suite it stands in
    module_statement: Option<(TextSize, Suite)>,
    /// the names the module's statements so far have bound
    bound: HashSet<String>,
    /// each read in a bound, constraint or default of a name python has not bound where the
    /// declaration is written, which may be ahead of the function the generic stands in
    unbound: HashSet<TextRange>,
}

impl Decider<'_> {
    /// whether python has not bound `name`, read by a list declared in the function around it
    /// when `local`, and otherwise ahead of the module's statement around it, where the
    /// declaration is written
    fn is_unbound(&self, name: &ExprName, local: bool) -> bool {
        // the function runs after the declaration does, so what the module has bound by then
        // says nothing of the declaration
        let hoisted = !local && self.scopes.iter().any(|scope| scope.class.is_none());
        self.types.is_forward_reference(name) == Some(true)
            || hoisted
                && matches!(
                    self.types.name_resolution(name),
                    Some(NameResolution::Module | NameResolution::DeclaredGlobal)
                )
                && !self.bound.contains(name.id.as_str())
    }

    /// what `class`, declared in the scope being visited, is read as
    fn class_written_as(&self, class: &StmtClassDef) -> String {
        let place = match self.scopes.last() {
            None => ClassPlace::Module,
            Some(scope) if scope.class.is_some() => ClassPlace::ClassBody,
            Some(_) => ClassPlace::Function,
        };
        class_written_as(self.source, self.written, self.visibility, class, place)
    }

    /// what the name written `name` at `range` is written as, where a visibility keyword renames
    /// it
    fn written_as(&self, name: &str, range: TextRange) -> String {
        self.visibility
            .iter()
            .find(|(renamed, _)| *renamed == range)
            .map_or(name, |(_, written)| written.as_str())
            .to_owned()
    }

    /// `expr` with the type parameters it reads written as they are declared, which is what tells
    /// apart two bounds that name different variables with the same spelling. a name read as a
    /// forward reference is marked with a NUL, which no source spells, as a declaration holding a
    /// string is another than one holding the class, or than one holding a string literal type
    fn spelled(&self, expr: &Expr, reads: &DeclaredReads) -> String {
        let edits: Vec<(TextRange, String)> = names_read(expr)
            .into_iter()
            .filter_map(|name| {
                if let Some((_, path)) = reads
                    .qualified
                    .iter()
                    .find(|(range, _)| *range == name.range)
                {
                    return Some((name.range, format!("\0{path}")));
                }
                if self.unbound.contains(&name.range) {
                    return Some((name.range, format!("\0{}", name.id)));
                }
                let list = self.types.type_parameter_list(name)?;
                let declared = if list == reads.list {
                    &reads.written
                } else {
                    &self.lists.get(&list)?.written
                };
                Some((name.range, declared.get(name.id.as_str())?.clone()))
            })
            .collect();
        sweep_substitutions(self.source, expr.range(), &edits)
    }

    /// what `param` declares: its kind, bound or constraints, default and variance. two
    /// parameters that declare the same thing in the same suite share one variable
    fn signature(&self, param: &TypeParam, reads: &DeclaredReads) -> String {
        let default = param
            .default()
            .map(|default| format!(", default={}", self.spelled(default, reads)))
            .unwrap_or_default();
        match param {
            TypeParam::TypeVar(tv) => {
                if tv.bound.as_deref().is_some_and(is_parameters_bound) {
                    return format!("ParamSpec({default})");
                }
                let bound = match tv.bound.as_deref() {
                    Some(constraints) if tv.is_type_mapping => {
                        format!(", constraints={}", self.spelled(constraints, reads))
                    }
                    Some(bound) => format!(", bound={}", self.spelled(bound, reads)),
                    None => String::new(),
                };
                let variance = match tv.variance {
                    Some(ruff_python_ast::Variance::Covariant) => ", covariant=True",
                    Some(ruff_python_ast::Variance::Contravariant) => ", contravariant=True",
                    Some(ruff_python_ast::Variance::Invariant) | None => "",
                };
                format!("TypeVar({bound}{default}{variance})")
            }
            TypeParam::TypeVarTuple(_) => format!("TypeVarTuple({default})"),
            TypeParam::ParamSpec(_) => format!("ParamSpec({default})"),
        }
    }

    /// the name a parameter declared as `source_name` with `signature` is bound to
    ///
    /// the first definition is named [`polyfilled_name`] (`T` → `_T`). a later one declaring
    /// the same thing in the same suite reuses that name, so python sees one object; any other
    /// takes a numeric suffix (`_T_1`, `_T_2`, …) the module does not spell, so it shadows
    /// neither an earlier definition nor a binding of the module's own
    fn name(&mut self, source_name: &str, signature: String, suite: Suite) -> String {
        let base = polyfilled_name(self.written, source_name);
        let signature = (signature, suite);
        let name = std::iter::once(base.clone())
            .chain((1u32..u32::MAX).map(|number| format!("{base}_{number}")))
            .find(|candidate| match self.signatures.get(candidate) {
                Some(existing) => *existing == signature,
                None => !self.written.taken(candidate),
            })
            .unwrap_or(base);
        self.signatures.entry(name.clone()).or_insert(signature);
        name
    }

    /// where the declarations of `type_params`, the list of the statement starting at `start`,
    /// are written ahead of, and the suite that statement stands in
    ///
    /// at module scope, unless a bound, constraint or default reads a name a scope around the
    /// generic binds — a class-level name, say, or a type parameter declared in such a scope —
    /// which a module-scope declaration would read before it exists
    fn anchor(
        &self,
        type_params: &ruff_python_ast::TypeParams,
        start: TextSize,
    ) -> (TextSize, Suite) {
        let Some(module_statement) = self.module_statement else {
            return (start, self.suite);
        };
        let reads_a_local = type_params.iter().any(|param| {
            let read = [
                match param {
                    TypeParam::TypeVar(tv) => tv.bound.as_deref(),
                    _ => None,
                },
                param.default(),
            ];
            read.into_iter().flatten().flat_map(names_read).any(|name| {
                match self.types.type_parameter_list(name) {
                    // a parameter kept as native syntax is in scope inside its generic alone
                    Some(list) => {
                        self.local_lists.contains(&list)
                            || list != type_params.range() && !self.lists.contains_key(&list)
                    }
                    None => self.types.name_resolution(name) == Some(NameResolution::Local),
                }
            })
        });
        if reads_a_local {
            (start, self.suite)
        } else {
            module_statement
        }
    }

    /// where the declarations of `type_params`, the list of a generic standing directly in a
    /// class body, are written when a bound, constraint or default reads a name of that class
    /// — and the path each such name is read through from there
    ///
    /// the class body is where those names are evaluated, and nothing but the class body
    /// sees a declaration written there: not `typing.get_type_hints`, not the method's own
    /// body, and not a function nested in it, whose annotations are evaluated when the method
    /// runs. so the declarations go ahead of the outermost of the classes the generic stands
    /// in, and read the class's names through the classes. a name any other scope binds, or
    /// a type parameter declared in one, keeps them where they are
    fn through_classes(
        &self,
        type_params: &ruff_python_ast::TypeParams,
    ) -> Option<(TextSize, Suite, QualifiedReads)> {
        // the classes the generic stands in, the innermost last, with no function between
        let first_class = self
            .scopes
            .iter()
            .rposition(|scope| scope.class.is_none())
            .map_or(0, |function| function + 1);
        let classes = &self.scopes[first_class..];
        let innermost = classes.last()?;
        let path: Vec<&str> = classes
            .iter()
            .filter_map(|scope| scope.class.as_deref())
            .collect();
        let mut qualified = Vec::new();
        for param in type_params {
            let read = match param {
                TypeParam::TypeVar(tv) if !tv.bound.as_deref().is_some_and(is_parameters_bound) => {
                    [tv.bound.as_deref(), param.default()]
                }
                // a `ParamSpec` or `TypeVarTuple` default is written without a way to read
                // a class's name through the class
                _ => [None, param.default()],
            };
            let cannot_qualify = !matches!(param, TypeParam::TypeVar(tv)
                if !tv.bound.as_deref().is_some_and(is_parameters_bound));
            for name in read.into_iter().flatten().flat_map(names_read) {
                if let Some(list) = self.types.type_parameter_list(name) {
                    if self.local_lists.contains(&list)
                        || list != type_params.range() && !self.lists.contains_key(&list)
                    {
                        return None;
                    }
                    continue;
                }
                if self.types.name_resolution(name) != Some(NameResolution::Local) {
                    continue;
                }
                // the list reads the names of the class it stands in, and no other class's
                if cannot_qualify || !innermost.names.contains(name.id.as_str()) {
                    return None;
                }
                let member = self.written_as(&name.id, name.range);
                qualified.push((name.range, format!("{}.{member}", path.join("."))));
            }
        }
        let outermost = classes.first()?;
        (!qualified.is_empty()).then_some((outermost.start, outermost.suite, qualified))
    }

    /// record how a type hoisted out of `name`, a generic kept as native syntax, reads each of
    /// its parameters `type_params`: through the classes around it, when there are only classes,
    /// each bound under its own name
    fn record_native(
        &mut self,
        type_params: &ruff_python_ast::TypeParams,
        name: &ruff_python_ast::Identifier,
        decorators: &[ruff_python_ast::Decorator],
    ) {
        if !keeps_its_name(self.source, decorators)
            || !self
                .scopes
                .iter()
                .all(|scope| scope.class.is_some() && scope.keeps_its_name)
        {
            return;
        }
        let path: Vec<&str> = self
            .scopes
            .iter()
            .filter_map(|scope| scope.class.as_deref())
            .chain(std::iter::once(name.as_str()))
            .collect();
        let path = path.join(".");
        let reads = type_params
            .iter()
            .enumerate()
            .map(|(index, param)| {
                (
                    param.name().id.to_string(),
                    format!("{path}.__type_params__[{index}]"),
                )
            })
            .collect();
        self.native.insert(type_params.range(), reads);
    }

    /// decide `type_params`, the list of the statement starting at `start`
    ///
    /// each bound and default of one `written_quoted` is a string, whatever it reads
    fn decide(
        &mut self,
        type_params: &ruff_python_ast::TypeParams,
        start: TextSize,
        kept_native: bool,
        written_quoted: bool,
    ) {
        if kept_native {
            return;
        }
        let (anchor, suite, qualified) = match self.through_classes(type_params) {
            Some((anchor, suite, qualified)) => (anchor, suite, qualified),
            None => {
                let (anchor, suite) = self.anchor(type_params, start);
                (anchor, suite, Vec::new())
            }
        };
        // declared inside a scope the module statement opens, where only that scope reads it
        let local = self
            .module_statement
            .is_some_and(|(module_statement, _)| module_statement != anchor);
        let mut reads = DeclaredReads {
            list: type_params.range(),
            written: HashMap::new(),
            qualified,
        };
        let mut names = Vec::new();
        for param in type_params {
            if param.default().is_some() {
                let kind = match param {
                    TypeParam::TypeVar(tv)
                        if tv.bound.as_deref().is_some_and(is_parameters_bound) =>
                    {
                        &mut self.defaults.param_spec
                    }
                    TypeParam::TypeVar(_) => &mut self.defaults.type_var,
                    TypeParam::ParamSpec(_) => &mut self.defaults.param_spec,
                    TypeParam::TypeVarTuple(_) => &mut self.defaults.type_var_tuple,
                };
                *kind = true;
            }
            let bound = match param {
                TypeParam::TypeVar(tv) => tv.bound.as_deref(),
                _ => None,
            };
            for name in [bound, param.default()]
                .into_iter()
                .flatten()
                .flat_map(names_read)
            {
                if self.is_unbound(name, local) {
                    self.unbound.insert(name.range);
                }
            }
            let mut signature = self.signature(param, &reads);
            if written_quoted && (bound.is_some() || param.default().is_some()) {
                signature.push('\0');
            }
            let source_name = param.name().id.as_str();
            let name = self.name(source_name, signature, suite);
            reads.written.insert(source_name.to_owned(), name.clone());
            names.push(name);
        }
        if local {
            self.local_lists.push(type_params.range());
        }
        self.lists.insert(
            type_params.range(),
            Declared {
                names,
                written: reads.written,
                anchor,
                qualified: reads.qualified,
            },
        );
    }
}

/// what the bounds and defaults of the type-parameter list being decided read
struct DeclaredReads {
    /// the list
    list: TextRange,
    /// its parameters named so far, by the name each is written with
    written: HashMap<String, String>,
    /// see [`Declared::qualified`]
    qualified: QualifiedReads,
}

impl<'ast> Visitor<'ast> for Decider<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        let entered = matches!(stmt, Stmt::ClassDef(_) | Stmt::FunctionDef(_))
            && self.module_statement.is_none();
        if entered {
            self.module_statement = Some((stmt.start(), self.suite));
        }
        let local_lists = self.local_lists.len();
        match stmt {
            Stmt::ClassDef(class) => {
                if let Some(tp) = class.type_params.as_deref() {
                    let native = is_native(self.config, &tp.type_params);
                    if native {
                        self.record_native(tp, &class.name, &class.decorator_list);
                    }
                    self.decide(tp, class.start(), native, false);
                }
            }
            // a `type def` is erased by its own pass, so none of its parameters is declared
            Stmt::FunctionDef(func) if ruff_python_ast::helpers::is_type_def(func) => {}
            Stmt::FunctionDef(func) => {
                if let Some(tp) = func.type_params.as_deref() {
                    let native = !tp.type_params.iter().any(is_some_hole)
                        && is_native(self.config, &tp.type_params);
                    if native {
                        self.record_native(tp, &func.name, &func.decorator_list);
                    }
                    self.decide(tp, func.start(), native, false);
                }
            }
            // an alias writes its declarations into its own replacement
            Stmt::TypeAlias(alias) => {
                if let Some(tp) = alias.type_params.as_deref() {
                    let native = is_native(self.config, &tp.type_params);
                    let module_statement = self.module_statement.take();
                    self.decide(tp, alias.start(), native, false);
                    self.module_statement = module_statement;
                }
                // a generic callable type in the value declares its list ahead of the alias,
                // where the alias's own list is already declared
                self.visit_expr(&alias.value);
                self.local_lists.truncate(local_lists);
                return;
            }
            _ => {}
        }
        // the scope the statement opens, which its body's declarations cannot be read in from
        // module scope
        let scope = match stmt {
            Stmt::ClassDef(class) => Some(Scope {
                names: class.body.iter().flat_map(bound_names).collect(),
                class: Some(self.class_written_as(class)),
                keeps_its_name: keeps_its_name(self.source, &class.decorator_list),
                start: class.start(),
                suite: self.suite,
            }),
            Stmt::FunctionDef(func) => Some(Scope {
                names: func
                    .parameters
                    .iter()
                    .map(|parameter| parameter.name().to_string())
                    .chain(func.body.iter().flat_map(bound_names))
                    .collect(),
                class: None,
                keeps_its_name: false,
                start: func.start(),
                suite: self.suite,
            }),
            _ => None,
        };
        let opens_scope = scope.is_some();
        self.scopes.extend(scope);
        walk_stmt(self, stmt);
        if opens_scope {
            self.scopes.pop();
        }
        self.local_lists.truncate(local_lists);
        if entered {
            self.module_statement = None;
        }
    }

    fn visit_body(&mut self, body: &'ast [Stmt]) {
        let outer = self.suite;
        if let Some(first) = body.first() {
            self.suite = Suite::Nested(first.start());
        }
        walk_body(self, body);
        self.suite = outer;
    }

    // basedpython: a generic callable type, `[T](t: T) -> T`, is written as a protocol whose
    // `__call__` is generic over its list, which below python 3.12 declares each parameter as
    // a `TypeVar` the way a function's list does
    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::CallableType(callable) = expr
            && let Some(tp) = callable.type_params()
        {
            self.decide(
                tp,
                callable.start(),
                is_native(self.config, &tp.type_params),
                true,
            );
        }
        walk_expr(self, expr);
    }
}

/// whether a definition with `decorators` is bound under the name it is written with, and to
/// the definition itself: no decorator of the author's, which may return anything, and no
/// visibility keyword, which renames it
pub(crate) fn keeps_its_name(source: &str, decorators: &[ruff_python_ast::Decorator]) -> bool {
    decorators.iter().all(|decorator| {
        super::source_util::is_synthetic_decorator(source, decorator)
            && !matches!(
                &decorator.expression,
                Expr::Name(name)
                    if matches!(name.id.as_str(), "private" | "protected" | "decorator_keyword")
            )
    })
}

/// a scope around a statement the polyfill visits
struct Scope {
    /// the names the scope binds
    names: HashSet<String>,
    /// the class's name, when the scope is a class body
    class: Option<String>,
    /// whether the class is bound under its own name, and to itself
    keeps_its_name: bool,
    /// where the statement opening the scope starts, and the suite it stands in
    start: TextSize,
    suite: Suite,
}

/// the names `stmt` binds in the scope it stands in
fn bound_names(stmt: &Stmt) -> impl Iterator<Item = String> {
    crate::runtime::bindings(stmt).into_keys()
}

/// the names `expr` reads
pub(super) fn names_read(expr: &Expr) -> Vec<&ExprName> {
    struct Reads<'a>(Vec<&'a ExprName>);
    impl<'a> Visitor<'a> for Reads<'a> {
        fn visit_expr(&mut self, expr: &'a Expr) {
            if let Expr::Name(name) = expr {
                self.0.push(name);
            }
            walk_expr(self, expr);
        }
    }
    let mut reads = Reads(Vec::new());
    reads.visit_expr(expr);
    reads.0
}

pub(crate) struct GenericPolyfillPass<'src> {
    source: &'src str,
    written: WrittenNames<'src>,
    quotes: &'src WrittenQuotes,
    qualified_names: &'src QualifiedNames,
    config: Config,
    decided: Rc<PolyfilledTypeParams>,
}

impl<'src> GenericPolyfillPass<'src> {
    pub(crate) fn new(
        source: &'src str,
        written: WrittenNames<'src>,
        quotes: &'src WrittenQuotes,
        qualified_names: &'src QualifiedNames,
        config: Config,
        decided: Rc<PolyfilledTypeParams>,
    ) -> Self {
        Self {
            source,
            written,
            quotes,
            qualified_names,
            config,
            decided,
        }
    }
}

/// the lowerings [`GenericPolyfillPass`] writes itself, see
/// [`TypeAwarePass::subsumes`](super::ast_driver::TypeAwarePass::subsumes)
const SUBSUMED: &[super::ast_driver::Lowering] = &[
    super::ast_driver::Lowering::TupleLiteralType,
    super::ast_driver::Lowering::AnonNamedTuple,
    super::ast_driver::Lowering::MatchType,
    super::ast_driver::Lowering::SymbolicTypeOp,
    super::ast_driver::Lowering::LiteralString,
    super::ast_driver::Lowering::TemplateType,
    super::ast_driver::Lowering::Modifiers,
    super::ast_driver::Lowering::VisibilityRename,
    super::ast_driver::Lowering::VarianceStrip,
    super::ast_driver::Lowering::RuntimeVariance,
    super::ast_driver::Lowering::ClassSubscript,
    super::ast_driver::Lowering::KwSubscript,
    super::ast_driver::Lowering::TypeIs,
    super::ast_driver::Lowering::Typeof,
    super::ast_driver::Lowering::TypeParameterName,
    super::ast_driver::Lowering::TopStar,
];

impl super::ast_driver::TypeAwarePass for GenericPolyfillPass<'_> {
    fn lowering(&self) -> Option<super::ast_driver::Lowering> {
        Some(super::ast_driver::Lowering::GenericPolyfill)
    }

    /// a header or alias it polyfills is re-printed with its type parameters renamed, and it
    /// re-renders what the lowerings inside wrote rather than their source — the symbolic
    /// folds, the `LiteralString` a `literal str` is written as, the private alias names, the
    /// tuple, named tuple and match types, the narrowing predicates and `typeof`s, and the
    /// variance keywords as `TypeVar` arguments
    fn subsumes(&self) -> &'static [super::ast_driver::Lowering] {
        SUBSUMED
    }

    fn run(
        &self,
        stmts: &[ruff_python_ast::Stmt],
        types: &dyn TypeInfo,
        ctx: &mut super::ast_driver::PassContext,
    ) {
        let mut inner = GenericPolyfill::new(self, types, ctx);
        for stmt in stmts {
            inner.visit_stmt(stmt);
        }
        // an edit we re-rendered with the typevar rename applied has to lose its
        // original, or the un-renamed text can still win the overlap race
        let superseded = std::mem::take(&mut inner.superseded);
        let withdrawn: Vec<usize> = ctx
            .text_edits
            .iter()
            .enumerate()
            .filter(|(_, (range, _))| superseded.contains(range))
            .map(|(index, _)| index)
            .collect();
        ctx.withdrawn_text_edits.extend(withdrawn);
        ctx.withdrawn_template_edits
            .extend(std::mem::take(&mut inner.carried_templates));
        let emits_any = inner.needed_imports_any;
        let emits_concatenate = inner.needed_imports_concatenate;
        for line in
            std::mem::take(&mut inner.needed_imports).into_lines(&inner.constructors, self.written)
        {
            ctx.required_imports.push(line);
        }
        if emits_any {
            ctx.required_imports
                .push(self.written.import_from("typing", &["Any"]));
        }
        if emits_concatenate {
            ctx.required_imports
                .push(self.written.import_from("typing", &["Concatenate"]));
        }
        for (at, prefix) in std::mem::take(&mut inner.statement_prefixes) {
            ctx.statement_inserts
                .push((at, vec![super::ast_driver::Fragment::Lit(prefix)]));
        }
        for fix in inner.edits {
            for edit in fix.edits() {
                let range = edit.range();
                let repl = edit.content().unwrap_or_default().to_owned();
                ctx.text_edits.push((range, repl));
            }
        }
    }
}

/// the expression of `root` at `range`
fn expression_at(root: &Expr, range: TextRange) -> Option<&Expr> {
    struct Finder<'a> {
        range: TextRange,
        found: Option<&'a Expr>,
    }
    impl<'a> Visitor<'a> for Finder<'a> {
        fn visit_expr(&mut self, expr: &'a Expr) {
            if self.found.is_some() || !expr.range().contains_range(self.range) {
                return;
            }
            if expr.range() == self.range {
                self.found = Some(expr);
                return;
            }
            walk_expr(self, expr);
        }
    }
    let mut finder = Finder { range, found: None };
    finder.visit_expr(root);
    finder.found
}

#[cfg(test)]
mod tests {
    use crate::{Config, transpile};
    use indoc::indoc;
    use ruff_python_ast::PythonVersion;

    fn check(input: &str, expected: &str) {
        assert_eq!(
            transpile(input, &Config::test_default()).unwrap(),
            crate::python_passthrough::lazify_expected(expected)
        );
    }

    fn check_at(input: &str, expected: &str, version: PythonVersion) {
        let config = Config {
            min_version: version,
            ..Config::test_default()
        };
        assert_eq!(
            transpile(input, &config).unwrap(),
            crate::python_passthrough::lazify_expected(expected)
        );
    }

    /// a type another lowering writes whole, inside two generics, names the parameters of both
    #[test]
    fn a_type_naming_the_parameters_of_two_generics_renames_both() {
        let config = Config {
            min_version: PythonVersion::PY311,
            ..Config::test_default()
        };
        for (annotation, written) in [
            (
                "v: ((X) -> Z) | None = None",
                "v: Callable[[_X], _Z] | None = None",
            ),
            (
                "v: list[(X) -> (Z) -> X] = []",
                "v: list[Callable[[_X], Callable[[_Z], _X]]] = []",
            ),
            (
                "type D[Q] = (map[Q], Z) -> X",
                "TypeAliasType(\"D\", Callable[[_by_subscript(map, _Q), _Z], _X], type_params=(_Q,))",
            ),
        ] {
            let out = transpile(
                &format!("class C[Z]:\n    def m[X](self, a: X) -> X:\n        {annotation}\n        return a\n"),
                &config,
            )
            .unwrap();
            assert!(out.contains(written), "{out}");
        }
    }

    /// the renames in a base reach the type another lowering writes there
    #[test]
    fn a_type_written_in_a_base_is_renamed() {
        let out = transpile(
            "class B[T]: ...\nclass C[Z](B[(Z) -> int]): ...\n",
            &Config {
                min_version: PythonVersion::PY311,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("class C(B[Callable[[_Z], int]], Generic[_Z]): ..."),
            "{out}"
        );
    }

    #[test]
    fn class_simple_typevar() {
        check(
            indoc! {"
                class Foo[T]: ...
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\")
                class Foo(Generic[_T]): ...
            "},
        );
    }

    #[test]
    fn class_with_base() {
        check(
            indoc! {"
                class Foo[T](Base): ...
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\")
                class Foo(Base, Generic[_T]): ...
            "},
        );
    }

    /// regression: a `protocol P[T]:` with no explicit base used to have the
    /// generics pass and the modifiers pass both create a base-parens list,
    /// producing invalid `class A(Protocol)(Generic[_T])`. generics now owns the
    /// whole base list, placing `Protocol` before `Generic`
    #[test]
    fn protocol_class_type_params_legacy() {
        check(
            indoc! {"
                protocol Foo[T]:
                    a: T
            "},
            indoc! {"
                from typing import Protocol, TypeVar, Generic
                _T = TypeVar(\"_T\")
                class Foo(Protocol, Generic[_T]):
                    a: _T
            "},
        );
    }

    /// a type-param protocol puts the runtime's base where it would put `Protocol`
    #[test]
    fn protocol_class_type_params_on_the_runtime_base() {
        for (version, base) in [
            (PythonVersion::PY313, "class Foo[T](_ByProtocol):"),
            (PythonVersion::PY311, "class Foo(_ByProtocol, Generic[_T]):"),
        ] {
            let out = transpile(
                "protocol Foo[T]:\n    def get(self) -> T\n",
                &Config {
                    min_version: version,
                    compatibility: false,
                    ..Config::test_default()
                },
            )
            .unwrap();
            assert!(out.contains(base), "{out}");
        }
    }

    /// on a native-PEP-695 target the type params stay `[T]` and `Protocol` is
    /// appended after them
    #[test]
    fn protocol_class_type_params_native() {
        check_at(
            indoc! {"
                protocol Foo[T]:
                    a: T
            "},
            indoc! {"
                from typing import Protocol
                class Foo[T](Protocol):
                    a: T
            "},
            PythonVersion::PY313,
        );
    }

    /// an explicit base composes: modifiers adds `Protocol` to the existing
    /// parens and generics adds `Generic` there too
    #[test]
    fn protocol_class_type_params_with_base() {
        check(
            indoc! {"
                protocol Foo[T](Bar):
                    a: T
            "},
            indoc! {"
                from typing import Protocol, TypeVar, Generic
                _T = TypeVar(\"_T\")
                class Foo(Bar, Protocol, Generic[_T]):
                    a: _T
            "},
        );
    }

    #[test]
    fn class_with_metaclass_keyword() {
        // the synthesized `Generic[_T]` is a positional base, so it must come
        // before the `metaclass=` keyword, not after the closing paren
        check(
            indoc! {"
                class Foo[T](Base, metaclass=ABCMeta): ...
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\")
                class Foo(Base, Generic[_T], metaclass=ABCMeta): ...
            "},
        );
    }

    #[test]
    fn class_with_only_metaclass_keyword() {
        check(
            indoc! {"
                class Foo[T](metaclass=ABCMeta): ...
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\")
                class Foo(Generic[_T], metaclass=ABCMeta): ...
            "},
        );
    }

    #[test]
    fn class_with_empty_parens() {
        check(
            indoc! {"
                class Foo[T](): ...
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\")
                class Foo(Generic[_T]): ...
            "},
        );
    }

    #[test]
    fn class_multiple_params() {
        check(
            indoc! {"
                class Map[K, V]: ...
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _K = TypeVar(\"_K\")
                _V = TypeVar(\"_V\")
                class Map(Generic[_K, _V]): ...
            "},
        );
    }

    #[test]
    fn class_bound_typevar() {
        check(
            indoc! {"
                class Foo[T: int]: ...
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\", bound=int)
                class Foo(Generic[_T]): ...
            "},
        );
    }

    #[test]
    fn class_bound_float_constant_typevar() {
        // `float.inf` in a bound must be erased to `float` when the bound is
        // copied into the synthesized `TypeVar(...)` call, or it `AttributeError`s
        // at runtime (the bound expression IS evaluated, unlike a native PEP 695
        // bound on 3.12+ under `from __future__ import annotations`).
        check(
            indoc! {"
                class Foo[T: float.inf]: ...
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\", bound=float)
                class Foo(Generic[_T]): ...
            "},
        );
    }

    #[test]
    fn class_bound_literal_typevar() {
        // Bound `1 | 2` must be rewritten to `Literal[1, 2]`, and the default
        // must not be silently dropped when a bound is present.
        check(
            indoc! {"
                class A[T: 1 | 2 = 1 | 2]: ...
            "},
            indoc! {"
                from typing import Generic, Literal
                from typing_extensions import TypeVar
                _T = TypeVar(\"_T\", bound=Literal[1, 2], default=Literal[1, 2])
                class A(Generic[_T]): ...
            "},
        );
    }

    #[test]
    fn bound_naming_an_earlier_type_parameter() {
        // the name a bound refers to is mangled by the list that declares it, so the text
        // spliced into `bound=` has to be mangled too — an unrenamed `T` here is a `NameError`
        // when the emitted module is imported, because the `TypeVar` call evaluates its bound
        check(
            indoc! {"
                def f[T, R: T](t: T, r: R) -> None: ...
            "},
            indoc! {"
                from typing import TypeVar
                _T = TypeVar(\"_T\")
                _R = TypeVar(\"_R\", bound=_T)
                def f(t: _T, r: _R) -> None: ...
            "},
        );
    }

    #[test]
    fn default_naming_an_earlier_type_parameter() {
        check(
            indoc! {"
                def f[T, R = T](t: T, r: R) -> None: ...
            "},
            indoc! {"
                from typing_extensions import TypeVar
                _T = TypeVar(\"_T\")
                _R = TypeVar(\"_R\", default=_T)
                def f(t: _T, r: _R) -> None: ...
            "},
        );
    }

    #[test]
    fn bound_naming_an_enclosing_type_parameter() {
        // `T` belongs to the class's list, so the method's own list does not mangle it; the
        // enclosing list's map has to reach the method's `TypeVar` call
        check(
            indoc! {"
                class Owner[T]:
                    def narrow[U: T](self, u: U) -> None: ...
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\")
                _U = TypeVar(\"_U\", bound=_T)
                class Owner(Generic[_T]):
                    def narrow(self, u: _U) -> None: ...
            "},
        );
    }

    #[test]
    fn class_default_typevar() {
        // Default-only TypeVar with literal default should also rewrite.
        check(
            indoc! {"
                class A[T = 1 | 2]: ...
            "},
            indoc! {"
                from typing import Generic, Literal
                from typing_extensions import TypeVar
                _T = TypeVar(\"_T\", default=Literal[1, 2])
                class A(Generic[_T]): ...
            "},
        );
    }

    #[test]
    fn generic_function() {
        check(
            indoc! {"
                def identity[T](x: T) -> T:
                    return x
            "},
            indoc! {"
                from typing import TypeVar
                _T = TypeVar(\"_T\")
                def identity(x: _T) -> _T:
                    return x
            "},
        );
    }

    #[test]
    fn class_body_rename() {
        check(
            indoc! {"
                class A[T]:
                    t: T
                    def method(self, x: T) -> T:
                        return x
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\")
                class A(Generic[_T]):
                    t: _T
                    def method(self, x: _T) -> _T:
                        return x
            "},
        );
    }

    /// a type parameter read anywhere in the body is renamed, however deep the statement it
    /// stands in: a class body runs its annotations as the class is made, so one missed in a
    /// loop there is a `NameError` on import
    #[test]
    fn a_type_parameter_is_renamed_in_every_compound_statement() {
        check(
            indoc! {"
                class A[T]:
                    for i in range(1):
                        a: T
                    while False:
                        b: T
                    with open(\"f\") as f:
                        c: T
                    try:
                        d: T
                    except Exception:
                        e: T
                    else:
                        g: T
                    finally:
                        h: T
                    match 1:
                        case 1:
                            k: T
                    def method(self) -> None:
                        for i in range(1):
                            m: list[T] = []
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\")
                class A(Generic[_T]):
                    for i in range(1):
                        a: _T
                    while False:
                        b: _T
                    with open(\"f\") as f:
                        c: _T
                    try:
                        d: _T
                    except Exception:
                        e: _T
                    else:
                        g: _T
                    finally:
                        h: _T
                    match 1:
                        case 1:
                            k: _T
                    def method(self) -> None:
                        for i in range(1):
                            m: list[_T] = []
            "},
        );
    }

    /// a folded operation is written as the type it folds to, which reads the parameters the
    /// operation read, so they are renamed in it too
    #[test]
    fn a_type_parameter_is_renamed_inside_a_fold() {
        check_at(
            indoc! {"
                def pair_up[T, U](values: (T, U) * int) -> (U, T) * int:
                    return values
            "},
            indoc! {"
                from typing import TypeVar
                _T = TypeVar(\"_T\")
                _U = TypeVar(\"_U\")
                def pair_up(values: tuple[_T | _U, ...]) -> tuple[_U | _T, ...]:
                    return values
            "},
            PythonVersion::PY311,
        );
    }

    #[test]
    fn a_rename_is_of_a_read_alone() {
        let out = transpile(
            indoc! {"
                class TT: ...
                class Outer:
                    class T: ...
                class C[T]:
                    def m(self, a: (T) -> \"T\", b: (T, Outer.T), c: (TT) -> T, d: (T: int) -> T): ...
            "},
            &Config::test_default(),
        )
        .unwrap();
        for expected in [
            // a quoted type is a string *literal type*, whose contents are data
            "a: Callable[[_T], Literal[\"T\"]]",
            "b: tuple[_T, Outer.T]",
            "c: Callable[[TT], _T]",
            "def __call__(self, T: \"int\") -> \"_T\": ...",
        ] {
            assert!(out.contains(expected), "{expected}:\n{out}");
        }
    }

    #[test]
    fn type_alias_simple() {
        // `float` in type position rewrites to `JustFloat` in basedpython
        check(
            indoc! {"
                type Point = tuple[float, float]
            "},
            indoc! {"
                from ty_extensions import JustFloat
                from typing_extensions import TypeAliasType
                Point = TypeAliasType(\"Point\", tuple[JustFloat, JustFloat])
            "},
        );
    }

    /// a `??` the alias value, bound or default holds is lowered by an edit of its own, which
    /// the polyfill writes into the call it replaces the declaration with, a type parameter
    /// the `??` reads renamed with the others
    #[test]
    fn a_coalesce_in_a_polyfilled_declaration_is_lowered() {
        check(
            indoc! {"
                from typing import Annotated
                d: dict[object, int] = {}
                type A[T] = Annotated[T, d.get(T) ?? 0]
                class B[T: Annotated[int, d.get(1) ?? 1] = Annotated[int, d.get(2) ?? 2]]: ...
            "},
            indoc! {"
                from typing_extensions import TypeVar, TypeAliasType
                from typing import Annotated, Generic
                d: dict[object, int] = {}
                _T = TypeVar(\"_T\")
                A = TypeAliasType(\"A\", Annotated[_T, ([__by_t_0__ for __by_t_0__ in (d.get(_T),) if __by_t_0__ is not None] or [0])[0]], type_params=(_T,))
                _T_1 = TypeVar(\"_T_1\", bound=Annotated[int, ([__by_t_0__ for __by_t_0__ in (d.get(1),) if __by_t_0__ is not None] or [1])[0]], default=Annotated[int, ([__by_t_0__ for __by_t_0__ in (d.get(2),) if __by_t_0__ is not None] or [2])[0]])
                class B(Generic[_T_1]): ...
            "},
        );
    }

    #[test]
    fn type_alias_generic() {
        check(
            indoc! {"
                type Vector[T] = list[T]
            "},
            indoc! {"
                from typing import TypeVar
                from typing_extensions import TypeAliasType
                _T = TypeVar(\"_T\")
                Vector = TypeAliasType(\"Vector\", list[_T], type_params=(_T,))
            "},
        );
    }

    /// pickle finds a class attribute by its path from the module, so an alias in a class body,
    /// and each parameter declared beside it, is named by the classes it stands in
    #[test]
    fn type_alias_in_a_class_body_is_named_by_its_classes() {
        check(
            indoc! {"
                class A:
                    type X = int
                    class B:
                        type Vector[T] = list[T]
                def f():
                    class C:
                        type Y = int
                    type Z = int
            "},
            indoc! {"
                from typing import TypeVar
                from typing_extensions import TypeAliasType
                class A:
                    X = TypeAliasType(\"A.X\", int)
                    class B:
                        _T = TypeVar(\"A.B._T\")
                        Vector = TypeAliasType(\"A.B.Vector\", list[_T], type_params=(_T,))
                def f():
                    class C:
                        Y = TypeAliasType(\"C.Y\", int)
                    Z = TypeAliasType(\"Z\", int)
            "},
        );
    }

    #[test]
    fn no_type_params_unchanged() {
        check(
            indoc! {"
                class Foo(Base): ...
            "},
            indoc! {"
                class Foo(Base): ...
            "},
        );
    }

    #[test]
    fn class_generic_unchanged_on_312() {
        // PEP 695 is native in 3.12+, so the polyfill must not fire
        let src = "class Foo[T]: ...\n";
        check_at(src, src, PythonVersion::PY312);
        check_at(src, src, PythonVersion::PY313);
        check_at(src, src, PythonVersion::PY314);
    }

    #[test]
    fn function_generic_unchanged_on_312() {
        let src = indoc! {"
            def identity[T](x: T) -> T:
                return x
        "};
        check_at(src, src, PythonVersion::PY312);
        check_at(src, src, PythonVersion::PY314);
    }

    #[test]
    fn type_alias_unchanged_on_312() {
        // PEP 695 native, so the alias statement passes through — but `float`
        // in type position still rewrites to `JustFloat`
        let src = "type Point = tuple[float, float]\n";
        let expected = indoc! {"
            from ty_extensions import JustFloat
            type Point = tuple[JustFloat, JustFloat]
        "};
        check_at(src, expected, PythonVersion::PY312);
        check_at(src, expected, PythonVersion::PY314);
    }

    #[test]
    fn function_default_downleveled_on_312() {
        // pep 696 defaults are 3.13-only syntax: a defaulted list on a 3.12
        // target polyfills like pre-3.12 code instead of passing through
        check_at(
            indoc! {"
                def f[T = int](x: T) -> T:
                    return x
            "},
            indoc! {"
                from typing_extensions import TypeVar
                _T = TypeVar(\"_T\", default=int)
                def f(x: _T) -> _T:
                    return x
            "},
            PythonVersion::PY312,
        );
    }

    #[test]
    fn function_default_unchanged_on_313() {
        let src = indoc! {"
            def f[T = int](x: T) -> T:
                return x
        "};
        check_at(src, src, PythonVersion::PY313);
        check_at(src, src, PythonVersion::PY314);
    }

    #[test]
    fn class_default_downleveled_on_312() {
        check_at(
            "class A[T = int]: ...\n",
            indoc! {"
                from typing import Generic
                from typing_extensions import TypeVar
                _T = TypeVar(\"_T\", default=int)
                class A(Generic[_T]): ...
            "},
            PythonVersion::PY312,
        );
    }

    #[test]
    fn class_bound_and_default_downleveled_on_312() {
        // the bound rides along into the polyfilled call next to the default
        check_at(
            "class A[T: int = int]: ...\n",
            indoc! {"
                from typing import Generic
                from typing_extensions import TypeVar
                _T = TypeVar(\"_T\", bound=int, default=int)
                class A(Generic[_T]): ...
            "},
            PythonVersion::PY312,
        );
    }

    #[test]
    fn class_default_unchanged_on_313() {
        let src = "class A[T = int]: ...\n";
        check_at(src, src, PythonVersion::PY313);
        check_at(src, src, PythonVersion::PY314);
    }

    #[test]
    fn only_defaulted_declarations_downlevel_on_312() {
        // gating is per declaration: the defaulted class polyfills while the
        // plain one keeps native pep 695 syntax
        check_at(
            indoc! {"
                class A[T = int]: ...
                class B[T]: ...
            "},
            indoc! {"
                from typing import Generic
                from typing_extensions import TypeVar
                _T = TypeVar(\"_T\", default=int)
                class A(Generic[_T]): ...
                class B[T]: ...
            "},
            PythonVersion::PY312,
        );
    }

    #[test]
    fn paramspec_and_typevartuple_defaults_downlevel_on_312() {
        // defaults on any parameter kind make the header 3.13-only syntax, so the whole
        // declaration polyfills. `typing`'s own `ParamSpec` and `TypeVarTuple` take no
        // `default=` below 3.13, so both come from `typing_extensions`. a keyword argument
        // cannot be starred, so a variadic's default is passed unpacked with `Unpack`
        check_at(
            indoc! {"
                class A[**P = [int]]: ...
                class B[*Ts = *tuple[int, str]]: ...
            "},
            indoc! {"
                from typing import Unpack, Generic
                from typing_extensions import TypeVarTuple, ParamSpec
                _P = ParamSpec(\"_P\", default=[int])
                class A(Generic[_P]): ...
                _Ts = TypeVarTuple(\"_Ts\", default=Unpack[tuple[int, str]])
                class B(Generic[*_Ts]): ...
            "},
            PythonVersion::PY312,
        );
    }

    /// a parameter specification spelled with the top-parameters bound takes its default as a
    /// parameter list, which python spells as a list
    #[test]
    fn a_parameters_bound_default_is_a_list() {
        check_at(
            "class A[P: (*: *, **: *) = (int, str)]: ...\n",
            indoc! {"
                from typing import Generic
                from typing_extensions import ParamSpec
                _P = ParamSpec(\"_P\", default=[int, str])
                class A(Generic[_P]): ...
            "},
            PythonVersion::PY312,
        );
        check_at(
            "class A[P: (*: *, **: *) = (int, str)]: ...\n",
            "class A[**P = [int, str]]: ...\n",
            PythonVersion::PY313,
        );
    }

    #[test]
    fn an_unchecked_parameters_default_is_an_ellipsis() {
        check_at(
            "class A[P: (...) = dynamic]: ...\n",
            "class A[**P = ...]: ...\n",
            PythonVersion::PY313,
        );
    }

    /// every list that says nothing about its parameters is python's `...`, in whichever place
    /// its `ParamSpec` stands
    #[test]
    fn an_unchecked_parameter_list_is_an_ellipsis() {
        for (argument, expected) in [
            ("A[dynamic]", "A[...]"),
            ("A[(*: *dynamic, **: **dynamic)]", "A[...]"),
            ("B[dynamic, int]", "B[..., int]"),
            ("C[int, dynamic]", "C[int, ...]"),
            ("list[B[dynamic, int]]", "list[B[..., int]]"),
        ] {
            check_at(
                &format!(
                    "class A[P: (...)]: ...\nclass B[P: (...), R]: ...\nclass C[T, P: (...)]: ...\na: {argument}\n"
                ),
                &format!(
                    "class A[**P]: ...\nclass B[**P, R]: ...\nclass C[T, **P]: ...\na: {expected}\n"
                ),
                PythonVersion::PY313,
            );
        }
    }

    #[test]
    fn any_parameter_list_is_the_top_of_an_ellipsis() {
        for (argument, expected) in [("A[*]", "Top[A[...]]"), ("B[*, int]", "Top[B[..., int]]")] {
            check_at(
                &format!("class A[P: (...)]: ...\nclass B[P: (...), R]: ...\na: {argument}\n"),
                &format!(
                    "from ty_extensions import Top\nclass A[**P]: ...\nclass B[**P, R]: ...\na: {expected}\n"
                ),
                PythonVersion::PY313,
            );
        }
    }

    /// a default needs the `TypeVar` from `typing_extensions` below 3.13, and the one a module
    /// imports from `typing` itself takes none. so the polyfill calls its own by a name the
    /// module does not spell, and the module's `TypeVar` keeps meaning what it imported
    #[test]
    fn a_default_calls_a_type_var_the_module_does_not_bind() {
        check_at(
            indoc! {"
                from typing import TypeVar
                U = TypeVar(\"U\")
                class A[T = int]: ...
            "},
            indoc! {"
                from typing_extensions import TypeVar as _TypeVar
                from typing import TypeVar, Generic
                U = TypeVar(\"U\")
                _T = _TypeVar(\"_T\", default=int)
                class A(Generic[_T]): ...
            "},
            PythonVersion::PY312,
        );
    }

    /// a constructor the polyfill writes is called by a name the module does not spell when the
    /// module binds that name to something other than the constructor
    #[test]
    fn a_constructor_the_module_binds_is_imported_under_another_name() {
        check_at(
            indoc! {"
                class Generic: ...
                class A[T, *Ts, **P]: ...
            "},
            indoc! {"
                from typing import TypeVar, TypeVarTuple, Unpack, ParamSpec, Generic as _Generic
                class Generic: ...
                _T = TypeVar(\"_T\")
                _Ts = TypeVarTuple(\"_Ts\")
                _P = ParamSpec(\"_P\")
                class A(_Generic[_T, *_Ts, _P]): ...
            "},
            PythonVersion::PY311,
        );
    }

    /// the `TypeVar` a type parameter is declared as is written into the module, where a
    /// binding of the module's own under the same name would be overwritten by it
    #[test]
    fn a_type_variable_the_module_binds_keeps_its_name() {
        check_at(
            indoc! {"
                from typing import TypeVar
                _T = TypeVar(\"_T\", bound=int)
                def legacy(x: _T) -> _T: ...
                def modern[T](x: T) -> T: ...
                class A[_T]: ...
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\", bound=int)
                def legacy(x: _T) -> _T: ...
                _T2 = TypeVar(\"_T2\")
                def modern(x: _T2) -> _T2: ...
                class A(Generic[_T2]): ...
            "},
            PythonVersion::PY311,
        );
    }

    /// a method that declares the type parameter's name `global` reads the module's binding, and
    /// one that binds the name itself reads its own, so neither is renamed to the `TypeVar`
    #[test]
    fn a_name_bound_elsewhere_keeps_its_spelling() {
        check(
            indoc! {"
                T = \"module level\"

                class Box[T]:
                    def module(self) -> str:
                        global T
                        return T

                    def own(self) -> int:
                        T = 1
                        return T

                    def parameter(self, x: T) -> T:
                        return x
            "},
            indoc! {"
                from typing import TypeVar, Generic
                T = \"module level\"

                _T = TypeVar(\"_T\")
                class Box(Generic[_T]):
                    def module(self) -> str:
                        global T
                        return T

                    def own(self) -> int:
                        T = 1
                        return T

                    def parameter(self, x: _T) -> _T:
                        return x
            "},
        );
    }

    /// a definition written into an `if` does not run when the `if` does not, so a function the
    /// module declares later gets a definition of its own, under a name that shadows neither.
    /// a method's is written ahead of its class, at module scope, where everything that reads
    /// it looks
    #[test]
    fn a_type_variable_is_bound_in_one_suite() {
        check_at(
            indoc! {"
                class C:
                    def m[T](self, x: T) -> T: ...
                if flag:
                    def g[T](x: T) -> T: ...
                def f[T](x: T) -> T: ...
                def h[T](x: T) -> T: ...
            "},
            indoc! {"
                from typing import TypeVar
                _T = TypeVar(\"_T\")
                class C:
                    def m(self, x: _T) -> _T: ...
                if flag:
                    _T_1 = TypeVar(\"_T_1\")
                    def g(x: _T_1) -> _T_1: ...
                def f(x: _T) -> _T: ...
                def h(x: _T) -> _T: ...
            "},
            PythonVersion::PY311,
        );
    }

    /// a function nested in another has its type variable declared at module scope too, ahead
    /// of the statement at module scope around it
    #[test]
    fn a_nested_function_declares_its_type_variable_at_module_scope() {
        check_at(
            indoc! {"
                @decorate
                def outer() -> None:
                    def inner[T](x: T) -> T: ...
            "},
            indoc! {"
                from typing import TypeVar
                _T = TypeVar(\"_T\")
                @decorate
                def outer() -> None:
                    def inner(x: _T) -> _T: ...
            "},
            PythonVersion::PY311,
        );
    }

    /// a bound that reads a class-level name is declared at module scope with the rest, and
    /// reads the name through the class. the class does not exist yet where the declaration
    /// is written, so the bound is a string, which `TypeVar` keeps as a forward reference. a
    /// declaration in the class body would be out of reach of `typing.get_type_hints`, and of
    /// a function nested in the method, whose annotations are evaluated when the method runs
    #[test]
    fn a_bound_reading_a_class_level_name_reads_it_through_the_class() {
        check_at(
            indoc! {"
                class C:
                    class Inner: ...
                    def m[T: Inner, U: T](self, x: T, y: U) -> T: ...
                    def n[V](self, v: V) -> V: ...
            "},
            indoc! {"
                from typing import TypeVar
                _T = TypeVar(\"_T\", bound=\"C.Inner\")
                _U = TypeVar(\"_U\", bound=_T)
                _V = TypeVar(\"_V\")
                class C:
                    class Inner: ...
                    def m(self, x: _T, y: _U) -> _T: ...
                    def n(self, v: _V) -> _V: ...
            "},
            PythonVersion::PY311,
        );
    }

    /// a bound, constraint or default may name a class python has not bound where the declaration
    /// is written: the class whose method it is of, or one further down. python 3.12 evaluates it
    /// only when it is asked for, so the declaration holds a string
    #[test]
    fn a_forward_reference_is_declared_as_a_string() {
        check_at(
            indoc! {"
                class A:
                    def m[T: A](self, t: T) -> T: ...
                    def n[U in (list[A], int)](self, u: U) -> U: ...
                def f[V: Later](v: V) -> V: ...
                class Later: ...
                def g[W: Later](w: W) -> W: ...
            "},
            indoc! {"
                from typing import TypeVar
                _T = TypeVar(\"_T\", bound=\"A\")
                _U = TypeVar(\"_U\", \"list[A]\", int)
                class A:
                    def m(self, t: _T) -> _T: ...
                    def n(self, u: _U) -> _U: ...
                _V = TypeVar(\"_V\", bound=\"Later\")
                def f(v: _V) -> _V: ...
                class Later: ...
                _W = TypeVar(\"_W\", bound=Later)
                def g(w: _W) -> _W: ...
            "},
            PythonVersion::PY311,
        );
    }

    /// a generic inside a function is declared ahead of the module's statement around it, where
    /// a class the function finds bound when it runs may not be
    #[test]
    fn a_bound_in_a_function_is_a_string_when_the_module_binds_it_later() {
        check_at(
            indoc! {"
                class Early: ...
                class A:
                    def m(self) -> None:
                        def f[T: A](t: T) -> T: ...
                        def g[U in (Later, int)](u: U) -> U: ...
                        def h[V: Early](v: V) -> V: ...
                class Later: ...
            "},
            indoc! {"
                from typing import TypeVar
                class Early: ...
                _T = TypeVar(\"_T\", bound=\"A\")
                _U = TypeVar(\"_U\", \"Later\", int)
                _V = TypeVar(\"_V\", bound=Early)
                class A:
                    def m(self) -> None:
                        def f(t: _T) -> _T: ...
                        def g(u: _U) -> _U: ...
                        def h(v: _V) -> _V: ...
                class Later: ...
            "},
            PythonVersion::PY311,
        );
    }

    /// a declaration holding a string is not the one holding the class, so the two are named
    /// apart, and what reads the first by name goes on finding it
    #[test]
    fn a_forward_reference_and_the_class_it_names_are_declared_apart() {
        check_at(
            indoc! {"
                class A:
                    def m[T: A](self, t: T) -> T: ...
                    def n[T: A](self, t: T) -> T: ...
                def f[T: A](t: T) -> T: ...
            "},
            indoc! {"
                from typing import TypeVar
                _T = TypeVar(\"_T\", bound=\"A\")
                class A:
                    def m(self, t: _T) -> _T: ...
                    def n(self, t: _T) -> _T: ...
                _T_1 = TypeVar(\"_T_1\", bound=A)
                def f(t: _T_1) -> _T_1: ...
            "},
            PythonVersion::PY311,
        );
    }

    /// a string literal type that spells a class's name is no reference to the class, and a generic
    /// callable type's bound is always a string, so neither shares the declaration of a bound that
    /// is spelled like it
    #[test]
    fn declarations_spelled_alike_that_hold_different_bounds_are_declared_apart() {
        let out = transpile(
            indoc! {"
                class A:
                    def m[T: A](self, t: T) -> T: ...
                def f[T: \"A\"](t: T) -> T: ...
                def g[T: A](t: T) -> T: ...
                def h(f: [T: A](t: T) -> T) -> None: ...
            "},
            &Config {
                min_version: PythonVersion::PY311,
                ..Config::test_default()
            },
        )
        .unwrap();
        let declared: Vec<&str> = out
            .lines()
            .filter(|line| line.contains("TypeVar(") && line.contains("bound="))
            .collect();
        assert_eq!(
            declared,
            [
                "_T = TypeVar(\"_T\", bound=\"A\")",
                "_T_1 = TypeVar(\"_T_1\", bound=Literal[\"A\"])",
                "_T_2 = TypeVar(\"_T_2\", bound=A)",
                "_T_3 = TypeVar(\"_T_3\", bound=\"A\")",
            ],
            "{out}"
        );
    }

    /// a name the module deletes is not bound for a declaration after it, though the function that
    /// reads it finds the later binding
    #[test]
    fn a_bound_in_a_function_is_a_string_where_the_module_deleted_the_name() {
        let out = transpile(
            indoc! {"
                class X: ...
                del X
                def m() -> None:
                    def n[T: X](t: T) -> T: ...
                class X: ...
            "},
            &Config {
                min_version: PythonVersion::PY311,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(out.contains("bound=\"X\""), "{out}");
    }

    /// in a class nested in another, the name is read through both
    #[test]
    fn a_bound_reading_a_nested_class_level_name_reads_it_through_every_class() {
        check_at(
            indoc! {"
                class A:
                    class B:
                        class Inner: ...
                        def m[T: Inner](self, x: T) -> T: ...
            "},
            indoc! {"
                from typing import TypeVar
                _T = TypeVar(\"_T\", bound=\"A.B.Inner\")
                class A:
                    class B:
                        class Inner: ...
                        def m(self, x: _T) -> _T: ...
            "},
            PythonVersion::PY311,
        );
    }

    /// a class-level name a visibility keyword renames is read through the class under the name
    /// it is written as, and so is a class it renames
    #[test]
    fn a_renamed_class_level_name_in_a_bound_is_read_as_it_is_written() {
        let out = transpile(
            indoc! {"
                class C:
                    protected class Pr: ...
                    def m[T: Pr](self, x: T) -> T: ...
                    def n[U: list[Pr]](self, x: U) -> U: ...
            "},
            &Config {
                min_version: PythonVersion::PY311,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(out.contains("bound=\"C._Pr\""), "{out}");
        assert!(out.contains("bound=\"list[C._Pr]\""), "{out}");
    }

    /// a class a visibility keyword renames is on the path of a class-level read as it is
    /// written
    #[test]
    fn a_renamed_class_is_read_through_as_it_is_written() {
        let out = transpile(
            indoc! {"
                private class C:
                    class In: ...
                    def m[T: In](self, x: T) -> T: ...
                    def n[U: (In, 1)](self, x: U) -> U: ...
                    class D[V = In]: ...
            "},
            &Config {
                min_version: PythonVersion::PY311,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(out.contains("bound=\"_C.In\""), "{out}");
        assert!(out.contains("bound=\"tuple[_C.In, Literal[1]]\""), "{out}");
        assert!(out.contains("default=\"_C.In\""), "{out}");
    }

    /// a class inside a function has its declarations written ahead of it in the function,
    /// where the method's body sees them as it sees the function's other names
    #[test]
    fn a_bound_reading_a_class_level_name_in_a_function_is_declared_in_the_function() {
        check_at(
            indoc! {"
                def f() -> object:
                    class C:
                        class Inner: ...
                        def m[T: Inner](self, x: T) -> T: ...
                    return C
            "},
            indoc! {"
                from typing import TypeVar
                def f() -> object:
                    _T = TypeVar(\"_T\", bound=\"C.Inner\")
                    class C:
                        class Inner: ...
                        def m(self, x: _T) -> _T: ...
                    return C
            "},
            PythonVersion::PY311,
        );
    }

    /// a bound that reads a name of the function around the generic is declared where that
    /// name is bound, as python would evaluate it
    #[test]
    fn a_bound_reading_a_function_local_name_is_declared_in_the_function() {
        check_at(
            indoc! {"
                def f() -> object:
                    class Local: ...
                    def g[T: Local](x: T) -> T:
                        return x
                    return g
            "},
            indoc! {"
                from typing import TypeVar
                def f() -> object:
                    class Local: ...
                    _T = TypeVar(\"_T\", bound=Local)
                    def g(x: _T) -> _T:
                        return x
                    return g
            "},
            PythonVersion::PY311,
        );
    }

    /// a numbered name is skipped when the module spells it, as the first name is
    #[test]
    fn a_numbered_type_variable_skips_a_name_the_module_binds() {
        check_at(
            indoc! {"
                _T_1 = 1
                def f[T: int](x: T) -> T: ...
                def g[T](x: T) -> T: ...
            "},
            indoc! {"
                from typing import TypeVar
                _T_1 = 1
                _T = TypeVar(\"_T\", bound=int)
                def f(x: _T) -> _T: ...
                _T_2 = TypeVar(\"_T_2\")
                def g(x: _T_2) -> _T_2: ...
            "},
            PythonVersion::PY311,
        );
    }

    /// a runtime helper is bound at module scope beside the definition, and the module never
    /// spells it, so a name the module leaves free can still be one
    #[test]
    fn a_type_variable_skips_a_runtime_helper_name() {
        check_at(
            "def f[force_unwrap](x: force_unwrap) -> force_unwrap: ...\n",
            indoc! {"
                from typing import TypeVar
                _force_unwrap2 = TypeVar(\"_force_unwrap2\")
                def f(x: _force_unwrap2) -> _force_unwrap2: ...
            "},
            PythonVersion::PY311,
        );
    }

    #[test]
    fn type_alias_default_downleveled_on_312() {
        check_at(
            "type Vector[T = int] = list[T]\n",
            indoc! {"
                from typing_extensions import TypeVar, TypeAliasType
                _T = TypeVar(\"_T\", default=int)
                Vector = TypeAliasType(\"Vector\", list[_T], type_params=(_T,))
            "},
            PythonVersion::PY312,
        );
    }

    #[test]
    fn type_alias_default_unchanged_on_313() {
        let src = "type Vector[T = int] = list[T]\n";
        check_at(src, src, PythonVersion::PY313);
        check_at(src, src, PythonVersion::PY314);
    }

    #[test]
    fn variance_covariant_polyfill() {
        check(
            indoc! {"
                class A[out T]: ...
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\", covariant=True)
                class A(Generic[_T]): ...
            "},
        );
    }

    #[test]
    fn variance_contravariant_polyfill() {
        check(
            indoc! {"
                class A[in T]: ...
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\", contravariant=True)
                class A(Generic[_T]): ...
            "},
        );
    }

    #[test]
    fn variance_bivariant_polyfill() {
        check(
            indoc! {"
                class A[in out T]: ...
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\")
                class A(Generic[_T]): ...
            "},
        );
    }

    #[test]
    fn variance_stripped_on_312() {
        check_at(
            "class A[out T]: ...\n",
            "class A[T]: ...\n",
            PythonVersion::PY312,
        );
        check_at(
            "class A[in T]: ...\n",
            "class A[T]: ...\n",
            PythonVersion::PY312,
        );
        check_at(
            "class A[in out T]: ...\n",
            "class A[T]: ...\n",
            PythonVersion::PY312,
        );
    }

    #[test]
    fn variance_with_bound_polyfill() {
        check(
            indoc! {"
                class A[out T: int]: ...
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\", bound=int, covariant=True)
                class A(Generic[_T]): ...
            "},
        );
    }

    #[test]
    fn type_mapping_polyfill() {
        check(
            indoc! {"
                class Foo[T in (int, str)]: ...
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\", int, str)
                class Foo(Generic[_T]): ...
            "},
        );
    }

    #[test]
    fn type_mapping_function_polyfill() {
        check(
            indoc! {"
                def f[T in (int, str)](x: T) -> T:
                    return x
            "},
            indoc! {"
                from typing import TypeVar
                _T = TypeVar(\"_T\", int, str)
                def f(x: _T) -> _T:
                    return x
            "},
        );
    }

    #[test]
    fn type_mapping_lowered_on_312() {
        check_at(
            "class Foo[T in (int, str)]: ...\n",
            "class Foo[T: (int, str)]: ...\n",
            PythonVersion::PY312,
        );
    }

    #[test]
    fn type_mapping_function_lowered_on_312() {
        check_at(
            indoc! {"
                def f[T in (int, str)](x: T) -> T:
                    return x
            "},
            indoc! {"
                def f[T: (int, str)](x: T) -> T:
                    return x
            "},
            PythonVersion::PY312,
        );
    }

    #[test]
    fn tuple_bound_is_not_constraints() {
        // In basedpython, `T: (int, str)` is a tuple-type upper bound, NOT
        // positional constraints. Use the type mapping `T in (int, str)` for that. the
        // bound lowers like any other type expression (matching the native
        // `class Foo[T: tuple[int, str]]` form), since the polyfill routes the
        // bound through the same type-expression lowerer
        check(
            indoc! {"
                class Foo[T: (int, str)]: ...
            "},
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\", bound=tuple[int, str])
                class Foo(Generic[_T]): ...
            "},
        );
    }

    /// `literal str` is the one type modifier python can spell, as `LiteralString`, so a
    /// polyfilled type parameter carries it in its bound, its tuple bound and its constraints,
    /// as the native spelling does from 3.12. the other modifiers have no spelling and erase,
    /// there as everywhere: a constraint copied from the source keeps the padding the keyword
    /// was blanked to, and a tuple bound, which is written out, is written without it
    #[test]
    fn a_literal_string_modifier_reaches_a_polyfilled_type_parameter() {
        check_at(
            indoc! {"
                def bounded[T: literal str](t: T) -> T:
                    return t
                def in_a_tuple[T: (literal str, literal int)](t: T) -> T:
                    return t
                def constrained[T in (literal str, literal int)](t: T) -> T:
                    return t
                class C[T: literal str]: ...
                type Alias[T: literal str] = list[T]
            "},
            indoc! {"
                from typing import LiteralString, TypeVar, Generic
                from typing_extensions import TypeAliasType
                _T = TypeVar(\"_T\", bound=LiteralString)
                def bounded(t: _T) -> _T:
                    return t
                _T_1 = TypeVar(\"_T_1\", bound=tuple[LiteralString, int])
                def in_a_tuple(t: _T_1) -> _T_1:
                    return t
                _T_2 = TypeVar(\"_T_2\", LiteralString, int)
                def constrained(t: _T_2) -> _T_2:
                    return t
                class C(Generic[_T]): ...
                Alias = TypeAliasType(\"Alias\", list[_T], type_params=(_T,))
            "},
            PythonVersion::PY311,
        );
    }

    /// the native spelling, where a tuple bound is written `tuple[...]` and the type mapping
    /// with python's own `:`
    #[test]
    fn a_literal_string_modifier_reaches_a_native_tuple_bound_and_constraints() {
        check_at(
            indoc! {"
                def in_a_tuple[T: (literal str, literal int)](t: T) -> T:
                    return t
                def constrained[T in (literal str, literal int)](t: T) -> T:
                    return t
            "},
            indoc! {"
                from typing import LiteralString
                def in_a_tuple[T: tuple[LiteralString, int]](t: T) -> T:
                    return t
                def constrained[T: (LiteralString, int)](t: T) -> T:
                    return t
            "},
            PythonVersion::PY312,
        );
    }

    #[test]
    fn type_mapping_on_type_alias_lowered_on_312() {
        check_at(
            "type X[T in (int, str)] = list[T]\n",
            "type X[T: (int, str)] = list[T]\n",
            PythonVersion::PY312,
        );
    }

    #[test]
    fn tuple_bound_rewritten_on_312() {
        // In .by, T: (int, str) is a tuple bound. Python 3.12+ treats (int, str)
        // as positional constraints, so we must rewrite to tuple[int, str].
        check_at(
            "class Foo[T: (int, str)]: ...\n",
            "class Foo[T: tuple[int, str]]: ...\n",
            PythonVersion::PY312,
        );
        check_at(
            "class Foo[T: (int, str)]: ...\n",
            "class Foo[T: tuple[int, str]]: ...\n",
            PythonVersion::PY314,
        );
    }

    #[test]
    fn mixed_tuple_bound_and_type_mapping_on_314() {
        // TTuple: (int, str) → tuple[int, str]; TConst in (int, str) → (int, str)
        check_at(
            indoc! {"
                class A[
                    TTuple: (int, str),
                    TConst in (int, str),
                ]: ...
            "},
            indoc! {"
                class A[
                    TTuple: tuple[int, str],
                    TConst: (int, str),
                ]: ...
            "},
            PythonVersion::PY314,
        );
    }

    // --- .py vs .by constraint semantics ---

    #[test]
    fn py_tuple_is_constraints() {
        // In .py files (is_python=true), T: (int, str) is standard Python constraint syntax.
        // The transpiler passes through unchanged; Python itself treats it as constraints.
        let src = "class Foo[T: (int, str)]: ...\n";
        let config = Config {
            is_python: true,
            ..Config::test_default()
        };
        assert_eq!(transpile(src, &config).unwrap(), src);
    }

    #[test]
    fn by_tuple_is_bound() {
        // In .by files, T: (int, str) is an upper bound (tuple type), not
        // constraints — and it lowers to `tuple[int, str]` like the native form
        check(
            "class Foo[T: (int, str)]: ...\n",
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\", bound=tuple[int, str])
                class Foo(Generic[_T]): ...
            "},
        );
    }

    #[test]
    fn intersection_bound_polyfilled() {
        // an `&` bound lowers to `Intersection[...]` even on the < 3.12 polyfill
        // path: the `TypeVar(bound=)` payload routes through the full type
        // lowerer, matching the native `class Foo[T: Intersection[A, B]]`
        check(
            "class Foo[T: A & B]: ...\n",
            indoc! {"
                from ty_extensions import Intersection
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\", bound=Intersection[A, B])
                class Foo(Generic[_T]): ...
            "},
        );
    }

    #[test]
    fn negation_bound_polyfilled() {
        check(
            "class Foo[T: not int]: ...\n",
            indoc! {"
                from ty_extensions import Not
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\", bound=Not[int])
                class Foo(Generic[_T]): ...
            "},
        );
    }

    #[test]
    fn leaf_composes_in_polyfilled_bound() {
        // per-leaf lowering still composes inside the spliced bound
        check(
            "class Foo[T: A & float]: ...\n",
            indoc! {"
                from ty_extensions import Intersection, JustFloat
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\", bound=Intersection[A, JustFloat])
                class Foo(Generic[_T]): ...
            "},
        );
    }

    /// a value another lowering writes whole reads the alias's own type parameters too, by the
    /// names the polyfill declares them under
    #[test]
    fn a_polyfilled_alias_renames_what_another_lowering_wrote() {
        let config = Config {
            min_version: PythonVersion::PY311,
            ..Config::test_default()
        };
        for (value, written) in [
            ("(int) -> Q", "Callable[[int], _Q]"),
            ("map[int] | Q", "_by_subscript(map, int) | _Q"),
            (
                "(KW[R=map[int]]) -> Q",
                "Callable[[KW[int, _by_subscript(map, int)]], _Q]",
            ),
            ("KW[R=int] | Q", "KW[int, int] | _Q"),
        ] {
            let out = transpile(
                &format!("class KW[T = int, R = str]: ...\ntype D[Q] = {value}\n"),
                &config,
            )
            .unwrap();
            assert!(
                out.contains(&format!("\"D\", {written}, type_params=(_Q,))")),
                "{out}"
            );
        }
    }

    #[test]
    fn parameters_bound_polyfill() {
        check(
            indoc! {"
                class A[P: (*: *, **: *)]: ...
            "},
            indoc! {"
                from typing import ParamSpec, Generic
                _P = ParamSpec(\"_P\")
                class A(Generic[_P]): ...
            "},
        );
    }

    #[test]
    fn parameters_bound_native_312() {
        check_at(
            indoc! {"
                class A[P: (*: *, **: *)]: ...
            "},
            indoc! {"
                class A[**P]: ...
            "},
            PythonVersion::PY312,
        );
    }

    #[test]
    fn parameters_subscript_tuple_to_list() {
        // call site: tuple slice rewrites to list so the polyfilled
        // ParamSpec receives the right shape at runtime
        check(
            indoc! {"
                class A[P: (*: *, **: *)]: ...
                A[(int, str)]
            "},
            indoc! {"
                from typing import ParamSpec, Generic
                _P = ParamSpec(\"_P\")
                class A(Generic[_P]): ...
                A[[int, str]]
            "},
        );
    }

    #[test]
    fn parameters_subscript_with_markers() {
        // `(int, str, /, name: str)` → `[int, str, Any]` — `/` dropped,
        // named-only field becomes `Any` since runtime ParamSpec only
        // carries positional types
        check(
            indoc! {"
                class A[P: (*: *, **: *)]: ...
                A[(int, str, /, name: str)]
            "},
            indoc! {"
                from typing import Any, ParamSpec, Generic
                _P = ParamSpec(\"_P\")
                class A(Generic[_P]): ...
                A[[int, str, Any]]
            "},
        );
    }

    #[test]
    fn parameters_subscript_with_markers_native_312() {
        check_at(
            indoc! {"
                class A[P: (*: *, **: *)]: ...
                A[(int, str, /, name: str)]
            "},
            indoc! {"
                from typing import Any
                class A[**P]: ...
                A[[int, str, Any]]
            "},
            PythonVersion::PY312,
        );
    }

    #[test]
    fn parameters_subscript_named_only() {
        check_at(
            indoc! {"
                class A[P: (*: *, **: *)]: ...
                A[(/, x: int)]
            "},
            indoc! {"
                from typing import Any
                class A[**P]: ...
                A[[Any]]
            "},
            PythonVersion::PY312,
        );
    }

    #[test]
    fn parameters_subscript_double_star_with_type() {
        // `**: T` (anonymous kwargs catch-all) drops in lowering since the
        // runtime ParamSpec list has no kwargs slot
        check_at(
            indoc! {"
                class A[P: (*: *, **: *)]: ...
                A[(int, **: str)]
            "},
            indoc! {"
                class A[**P]: ...
                A[[int]]
            "},
            PythonVersion::PY312,
        );
    }

    #[test]
    fn parameters_subscript_variadic() {
        // `*: T` (anonymous variadic) — encoded as Starred in elts. lowered
        // to `Any` in paramspec list since runtime form has no variadic slot
        check_at(
            indoc! {"
                class A[P: (*: *, **: *)]: ...
                A[(int, *: str)]
            "},
            indoc! {"
                from typing import Any
                class A[**P]: ...
                A[[int, Any]]
            "},
            PythonVersion::PY312,
        );
    }

    #[test]
    fn a_parameter_list_lowers_wherever_its_param_spec_stands() {
        let declarations = indoc! {"
            class A[P: (*: *, **: *)]: ...
            class C[P: (*: *, **: *), R]: ...
            class D[T, P: (*: *, **: *)]: ...
            class V[*Ts, P: (*: *, **: *)]: ...
            type X[P: (*: *, **: *), R] = (**P) -> R
        "};
        let lowered_declarations = indoc! {"
            from typing import Callable
            class A[**P]: ...
            class C[**P, R]: ...
            class D[T, **P]: ...
            class V[*Ts, **P]: ...
            type X[**P, R] = Callable[P, R]
        "};
        for (written, lowered) in [
            ("C[(int, str), str]", "C[[int, str], str]"),
            ("C[(int,), str]", "C[[int], str]"),
            ("C[(), str]", "C[[], str]"),
            ("A[()]", "A[[]]"),
            // a tuple that is not a `ParamSpec`'s is a tuple type
            (
                "C[(int, str), (int, str)]",
                "C[[int, str], tuple[int, str]]",
            ),
            (
                "D[(int, str), (int, str)]",
                "D[tuple[int, str], [int, str]]",
            ),
            (
                "V[int, (int, str), (bool, str)]",
                "V[int, tuple[int, str], [bool, str]]",
            ),
            ("X[(int, str), bool]", "X[[int, str], bool]"),
            ("C[R=str, P=(int, str)]", "C[[int, str], str]"),
            ("A[...]", "A[...]"),
            // what the list holds lowers as a type of its own
            ("A[((int, str), str)]", "A[[tuple[int, str], str]]"),
            ("A[(int?, str)]", "A[[int | None, str]]"),
            (
                "C[((int) -> str, int), str]",
                "C[[Callable[[int], str], int], str]",
            ),
            (
                "C[(A[(int, str)], int), str]",
                "C[[A[[int, str]], int], str]",
            ),
        ] {
            check_at(
                &format!("{declarations}def f(a: {written}): ...\n"),
                &format!("{lowered_declarations}def f(a: {lowered}): ...\n"),
                PythonVersion::PY313,
            );
        }
    }

    #[test]
    fn an_unspecified_parameter_list_is_an_ellipsis() {
        // python reads `A[Any]` as the list `[Any]`
        check_at(
            indoc! {"
                class A[P: (*: *, **: *)]: ...
                class C[P: (*: *, **: *), R]: ...
                def f(a: A[dynamic], b: C[dynamic, int], c: A[dynamic]?): ...
            "},
            indoc! {"
                class A[**P]: ...
                class C[**P, R]: ...
                def f(a: A[...], b: C[..., int], c: A[...] | None): ...
            "},
            PythonVersion::PY313,
        );
        check_at(
            indoc! {"
                class A[P: (*: *, **: *)]: ...
                def f(a: A[*]): ...
            "},
            indoc! {"
                from ty_extensions import Top
                class A[**P]: ...
                def f(a: Top[A[...]]): ...
            "},
            PythonVersion::PY313,
        );
    }

    #[test]
    fn a_named_parameter_list_is_no_named_tuple() {
        check_at(
            indoc! {"
                class C[P: (*: *, **: *), R]: ...
                def f(a: C[(a: int, b: str), str]): ...
            "},
            indoc! {"
                from typing import Any
                class C[**P, R]: ...
                def f(a: C[[Any, Any], str]): ...
            "},
            PythonVersion::PY313,
        );
    }

    #[test]
    fn parameters_subscript_native_312() {
        check_at(
            indoc! {"
                class A[P: (*: *, **: *)]: ...
                A[(int, str)]
            "},
            indoc! {"
                class A[**P]: ...
                A[[int, str]]
            "},
            PythonVersion::PY312,
        );
    }

    #[test]
    fn parameters_function_polyfill() {
        check(
            indoc! {"
                def f[P: (*: *, **: *)](): ...
            "},
            indoc! {"
                from typing import ParamSpec
                _P = ParamSpec(\"_P\")
                def f(): ...
            "},
        );
    }

    /// the top-parameters bound is structural, so it pulls in no import of its own and leaves
    /// the module's existing `typing` imports alone
    #[test]
    fn parameters_bound_needs_no_import() {
        check(
            indoc! {"
                from typing import TypeVar

                class A[P: (*: *, **: *)]: ...
            "},
            indoc! {"
                from typing import TypeVar, ParamSpec, Generic

                _P = ParamSpec(\"_P\")
                class A(Generic[_P]): ...
            "},
        );
    }

    #[test]
    fn by_type_mapping_is_constraints() {
        // In .by files, `T in (int, str)` is constraints.
        check(
            "class Foo[T in (int, str)]: ...\n",
            indoc! {"
                from typing import TypeVar, Generic
                _T = TypeVar(\"_T\", int, str)
                class Foo(Generic[_T]): ...
            "},
        );
    }

    /// `some int` declares a type parameter named after its parameter. the parser gives the
    /// list it synthesizes the parameter list's range, which has no brackets to remove
    #[test]
    fn some_parameter() {
        check(
            indoc! {"
                def inc(n: some int) -> int:
                    return n + 1
            "},
            indoc! {"
                from typing import TypeVar
                _n = TypeVar(\"_n\", bound=int)
                def inc(n: _n) -> int:
                    return n + 1
            "},
        );
    }

    /// native syntax has nowhere to declare a `some` hole, so it is a `TypeVar` at every
    /// version, and the signature's other reads of it are renamed with it
    #[test]
    fn some_parameter_read_by_the_return_type() {
        check_at(
            indoc! {"
                def echo[T](x: T, n: some int) -> n:
                    return n
            "},
            indoc! {"
                from typing import TypeVar
                _T = TypeVar(\"_T\")
                _n = TypeVar(\"_n\", bound=int)
                def echo(x: _T, n: _n) -> _n:
                    return n
            "},
            PythonVersion::PY313,
        );
    }

    /// the body reads a `some` parameter under its own name, which the hole shares, in a
    /// nested definition too
    #[test]
    fn a_some_parameter_is_not_renamed_in_the_body() {
        check(
            indoc! {"
                def show(n: some int) -> n:
                    def inner() -> None:
                        print(n)
                    inner()
                    return n
            "},
            indoc! {"
                from typing import TypeVar
                _n = TypeVar(\"_n\", bound=int)
                def show(n: _n) -> _n:
                    def inner() -> None:
                        print(n)
                    inner()
                    return n
            "},
        );
    }

    /// a bound is evaluated when the `TypeVar` is made, so below 3.10 an optional in it is
    /// the `Union` the optional lowering spells for that version, written whole
    #[test]
    fn an_optional_bound_below_310() {
        check_at(
            indoc! {"
                def f[T: int?](x: T) -> T:
                    return x
                def g(n: some int?) -> int:
                    return 0
                type B = int?
            "},
            indoc! {"
                from __future__ import annotations
                from typing import TypeVar, Union
                from typing_extensions import TypeAliasType
                _T = TypeVar(\"_T\", bound=Union[int, None])
                def f(x: _T) -> _T:
                    return x
                _n = TypeVar(\"_n\", bound=Union[int, None])
                def g(n: _n) -> int:
                    return 0
                B = TypeAliasType(\"B\", Union[int, None])
            "},
            PythonVersion::PY39,
        );
    }

    /// an optional of an optional keeps its outer layer as the runtime `Optional` wrapper,
    /// which the bound writes once
    #[test]
    fn a_nested_optional_bound() {
        let output = crate::transpile(
            "def f[T: int??](x: T) -> T:\n    return x\n",
            &crate::Config {
                min_version: PythonVersion::PY311,
                ..crate::Config::test_default()
            },
        )
        .expect("transpile failed");
        assert!(
            output.contains("TypeVar(\"_T\", bound=Optional[int | None])"),
            "unexpected output:\n{output}"
        );
    }

    /// a generic class nested in another reads the outer one's parameters, its own list or not
    #[test]
    fn a_nested_generic_class_reads_the_outer_parameters() {
        let out = transpile(
            "class C[X]:\n    class D[Y]:\n        a: (X) -> Y\n        def m(self, x: X? = None, y: list[X] | None = None) -> Y: ...\n",
            &crate::Config::test_default(),
        )
        .unwrap();
        for written in [
            "a: Callable[[_X], _Y]",
            "x: Optional[_X | None] = None, y: list[_X] | None = None) -> _Y",
        ] {
            assert!(out.contains(written), "`{written}` is missing from:\n{out}");
        }
    }

    /// a name is the type parameter only where it reads it: a parameter, a lambda's parameter and
    /// a class spelled like it are bindings of their own
    #[test]
    fn a_shadowing_binding_keeps_its_name() {
        let out = transpile(
            indoc! {"
                from typing import Annotated
                class C[X, Y]:
                    def m[Z](self, z: Z):
                        class X: ...
                        def f(v: (X, Y) -> Z, w: X): ...
                        def g(Y: int, u: (Y) -> X): ...
                        type A[Q] = list[Annotated[Q, (lambda Q: Q + 1)(3)]]
            "},
            &crate::Config::test_default(),
        )
        .unwrap();
        for written in [
            "def f(v: Callable[[X, _Y], _Z], w: X): ...",
            "def g(Y: int, u: Callable[[_Y], X]): ...",
            "list[Annotated[_Q, (lambda Q: Q + 1)(3)]]",
        ] {
            assert!(out.contains(written), "`{written}` is missing from:\n{out}");
        }
    }

    /// a `some T` is always declared as a `TypeVar`, which is declared where a `T` kept as native
    /// syntax is in scope
    #[test]
    fn a_some_parameter_bounded_by_a_native_parameter_is_declared_beside_it() {
        let out = transpile(
            "class C[T]:\n    def f(self, s: some (T, 1)): ...\n",
            &crate::Config {
                min_version: PythonVersion::PY313,
                ..crate::Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains(
                "    _s = TypeVar(\"C._s\", bound=tuple[T, Literal[1]])\n    def f(self, s: _s)"
            ),
            "{out}"
        );
    }
}
