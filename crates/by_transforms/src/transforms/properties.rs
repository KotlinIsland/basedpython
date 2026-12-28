//! Type-aware pass: basedpython property accessor blocks.
//!
//! The parser has already lowered a class-body `var`/`let` declaration carrying
//! an indented `get`/`set`/`field` suite into standard python `@property`
//! members (see `parse_property_accessors`): a backing-field declaration, a
//! getter tagged with the synthetic `__property__` marker, and — for a mutable
//! `var` — a setter decorated `@<name>.setter`. `field` was rewritten to the
//! backing attribute there, so ty type-checks the property with no special rule for
//! the keyword and this pass only has to emit the matching source.
//!
//! The marker's range spans the *whole* construct (the declaration line plus the
//! accessor suite), so the lowering is a single replacement of that span:
//!
//! ```text
//! var age: int = 0          ->    def __init__(self) -> None:
//!     get() = field                   self._age: int = 0
//!     set(value):                 @property
//!         assert value >= 0       def age(self) -> int:
//!         field = value               return self._age
//!                                 @age.setter
//!                                 def age(self, value: int) -> None:
//!                                     assert value >= 0
//!                                     self._age = value
//! ```
//!
//! Type positions and the backing initialiser are emitted as `Fragment::Src`
//! passthroughs, so a sibling pass's lowering inside them (a `T?` optional, a
//! callable arrow) composes instead of being clobbered. Accessor *bodies* are
//! re-rendered from the AST rather than passed through, because the `field`
//! rewrite means the original source no longer matches. Re-rendering is what makes
//! the in-AST rewrites (`field`, the narrow view, a `private` retarget) come out
//! right, but it discards any *text* edit a sibling pass emitted inside the body —
//! so a basedpython construct written there is not lowered. When the un-lowered
//! form is invalid python the final syntax check catches it; when it is valid
//! python meaning something else (`super.a` stays `super.a`) nothing would, so
//! the driver reports the edit it left out instead, unless the lowering is one
//! this pass writes itself ([`TypeAwarePass::subsumes`]).
//!
//! A backing field's initialiser is emitted into `__init__` (synthesized when the
//! class has none) so each instance gets its own storage — a class-body
//! `_items: list[int] = []` would be one list shared by every instance.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;
use std::rc::Rc;

use ruff_python_ast::helpers::{MemberVisibility, property_backing_name, word_token_ranges};
use ruff_python_ast::token::{Tokens, parenthesized_range};
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{
    AnyNodeRef, Expr, ExprRef, PropertyConstruct, Stmt, StmtClassDef, StmtFunctionDef,
};
use ruff_python_stdlib::basedpython::visibility_rename;
use ruff_text_size::{Ranged, TextRange, TextSize};

use super::ast_driver::{Fragment, PassContext, TypeAwarePass, render_stmt};
use super::generics::names_read;
use super::operand::Operand;
use super::repeated_underscore::WrittenNames;
use super::source_util::{
    PrologueStatement, body_prologue, first_body_statement, line_indent, line_start,
    parenthesized_value_range,
};
use crate::functions::FunctionRecord;
use crate::type_info::TypeInfo;

/// The source range of each single-expression accessor's value, keyed by the
/// range the statement holding it reports.
///
/// An expression's range stops *inside* its grouping parentheses, and the parser
/// gives the synthesized `return` the expression's own range, so a value written
/// across lines —
///
/// ```text
///     let total: float
///         get() = (
///             self.a + self.b
///         )
/// ```
///
/// — reports a range beginning on the line below the accessor and ending before
/// the `)`. Passing that range through drops both parentheses, and with them the
/// only thing holding the value on one logical line. The parentheses are visible
/// in the parse's tokens and nowhere in the tree, so they are measured here and
/// looked up later by the statement's range.
pub(crate) type ValueRanges = HashMap<TextRange, TextRange>;

/// Measures every single-expression function body in `suite`, at any depth.
///
/// The accessor itself is the node the measurement is taken against: its range
/// runs from the `get` keyword to the closing parenthesis, so the `(` opening the
/// value falls between it and the expression, which is where the parentheses can
/// be seen. Measuring against the statement holding the value would find nothing,
/// because that statement reports the expression's range exactly.
pub(crate) fn collect_value_ranges(suite: &[Stmt], tokens: &Tokens) -> ValueRanges {
    let mut collector = ValueRangeCollector {
        tokens,
        ranges: HashMap::new(),
    };
    for stmt in suite {
        collector.visit_stmt(stmt);
    }
    collector.ranges
}

struct ValueRangeCollector<'a> {
    tokens: &'a Tokens,
    ranges: ValueRanges,
}

/// The value of a body that is one expression, and the statement holding it.
fn single_value(func: &StmtFunctionDef) -> Option<(&Stmt, &Expr)> {
    let [only] = func.body.as_slice() else {
        return None;
    };
    let value = match only {
        Stmt::Return(ret) => ret.value.as_deref()?,
        Stmt::Expr(expr) => &expr.value,
        _ => return None,
    };
    Some((only, value))
}

impl<'ast> Visitor<'ast> for ValueRangeCollector<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let Stmt::FunctionDef(func) = stmt
            && let Some((holder, value)) = single_value(func)
            && let Some(range) =
                parenthesized_range(ExprRef::from(value), AnyNodeRef::from(func), self.tokens)
        {
            self.ranges.insert(holder.range(), range);
        }
        walk_stmt(self, stmt);
    }
}

/// writes accessor bodies, for a property of a class and for one an `extension` adds
#[derive(Clone)]
pub(crate) struct AccessorBodies<'src> {
    source: &'src str,
    value_ranges: Rc<ValueRanges>,
}

impl<'src> AccessorBodies<'src> {
    pub(crate) fn new(source: &'src str, value_ranges: ValueRanges) -> Self {
        Self {
            source,
            value_ranges: Rc::new(value_ranges),
        }
    }

    /// `stmt`'s source range, widened to take in the grouping parentheses around
    /// it when it is a parenthesized expression
    fn value_range(&self, stmt: &Stmt) -> TextRange {
        self.value_ranges
            .get(&stmt.range())
            .copied()
            .unwrap_or_else(|| stmt.range())
    }

    /// the fragments for one accessor's body
    ///
    /// the body is emitted as a **source passthrough**, so any lowering a sibling
    /// pass emitted inside it survives — `super.a` becomes `super().a`, a `??`
    /// expands, and so on. that means this pass's own `field` rewrite cannot ride
    /// on the AST (which a passthrough ignores), so it is emitted as a text edit
    /// per occurrence, materialized inside the passthrough by the driver
    ///
    /// a synthesized accessor (a pass-through getter or setter the author never
    /// wrote) has no source to pass through, so it is rendered from the AST
    ///
    /// `backing_name` is the attribute the accessor's `field` is
    pub(crate) fn fragments(
        &self,
        func: &StmtFunctionDef,
        body_indent: &str,
        backing_name: &str,
        ctx: &mut PassContext,
    ) -> Vec<Fragment> {
        let Some(first) = func.body.first() else {
            return vec![Fragment::Lit(format!("{body_indent}..."))];
        };
        if first.range().is_empty() {
            // synthesized: nothing in the source corresponds to it
            return vec![Fragment::Lit(render_body(&func.body, body_indent))];
        }

        for stmt in &func.body {
            let mut finder = FieldAccessFinder {
                backing: backing_name,
                edits: Vec::new(),
            };
            finder.visit_stmt(stmt);
            ctx.text_edits.extend(
                finder
                    .edits
                    .into_iter()
                    .map(|range| (range, format!("self.{backing_name}"))),
            );
        }

        // a single-expression accessor (`get() = <expr>`) sits on the accessor's own
        // line; a block accessor's statements start on lines of their own, and
        // passing those through keeps their relative indentation intact
        //
        // the value is measured with its grouping parentheses, so a value written
        // across several lines is still recognised as the accessor's own — the `(`
        // is on the accessor's line even when the expression inside it is not. it
        // is also passed through whole, parentheses included, which is what lets
        // the continuation lines keep their source column: inside parentheses they
        // are continuations rather than a block, so their depth means nothing
        // a `get() = <expr>` accessor's `return` exists only in the AST, so the
        // parser gives it the expression's own range; a `return` the author wrote
        // starts at the keyword, several characters earlier. that is an exact fact
        // about which shape this is, where the line position is only a proxy for it
        // — and the proxy is wrong both for a value held off the accessor's line by a
        // backslash, which came out as a body with no `return` at all, and for a
        // suite written on the accessor's line, whose `get(): pass` came out as
        // `return pass`
        let synthesized_return = matches!(
            first,
            Stmt::Return(ret)
                if ret.value.as_ref().is_some_and(|v| v.range() == first.range())
        );
        if synthesized_return {
            return vec![
                Fragment::Lit(format!("{body_indent}return ")),
                Fragment::Src(self.value_range(first)),
            ];
        }
        // a suite on the accessor's own line — `get(): pass`, `set(v): a = v; field = a`,
        // and `set(v) = <expr>`, whose expression stands as the statement — can only
        // hold simple statements, so each one becomes a body line of its own
        if line_start(self.source, first.range().start())
            == line_start(self.source, func.range().start())
        {
            let mut frags = Vec::new();
            for (idx, stmt) in func.body.iter().enumerate() {
                if idx > 0 {
                    frags.push(Fragment::Lit("\n".to_owned()));
                }
                frags.push(Fragment::Lit(body_indent.to_owned()));
                frags.push(Fragment::Src(self.value_range(stmt)));
            }
            frags
        } else {
            // the source body sits at the accessor suite's indent; the emitted
            // `def`'s body sits at the method's. every line has to shift by the
            // difference, or a statement whose body spans lines (an `if`) keeps
            // its source column and lands at the wrong depth — invalid python
            // when the shift is not a multiple of the block indent, and silently
            // over-nested when it is
            let source_indent = line_indent(self.source, first.range().start());
            let spans = self.reindented_line_spans(func, source_indent, body_indent);
            let mut frags = Vec::new();
            for (idx, (prefix, span)) in spans.into_iter().enumerate() {
                if idx > 0 {
                    frags.push(Fragment::Lit("\n".to_owned()));
                }
                frags.push(Fragment::Lit(prefix));
                frags.push(Fragment::Src(span));
            }
            frags
        }
    }

    /// the accessor body as `(emitted indent, source span)` pairs, one per line
    /// the body is re-indented at
    ///
    /// a line is only split off — and so re-indented — when its start is outside
    /// every string literal in the body: the continuation lines of a multi-line
    /// string are part of the value, and shifting them would change it. each span
    /// stays a source range, so the sibling lowerings written inside the body
    /// still materialize within it
    fn reindented_line_spans(
        &self,
        func: &StmtFunctionDef,
        source_indent: &str,
        body_indent: &str,
    ) -> Vec<(String, TextRange)> {
        let mut strings = StringSpanFinder { spans: Vec::new() };
        for stmt in &func.body {
            strings.visit_stmt(stmt);
        }
        let inside_string =
            |offset: TextSize| strings.spans.iter().any(|span| span.contains(offset));

        let mut spans = Vec::new();
        for stmt in &func.body {
            let mut cursor = stmt.range().start();
            let mut prefix = body_indent.to_owned();
            let end = stmt.range().end();
            // walk the statement's remaining lines, cutting at each newline whose
            // following line begins outside a string
            let mut offset = cursor;
            while let Some(relative) = self.source[usize::from(offset)..usize::from(end)].find('\n')
            {
                let newline = offset + TextSize::try_from(relative).expect("offset fits u32");
                let next_line = newline + TextSize::from(1u32);
                offset = next_line;
                if next_line >= end || inside_string(next_line) {
                    continue;
                }
                spans.push((std::mem::take(&mut prefix), TextRange::new(cursor, newline)));
                let line = &self.source[usize::from(next_line)..];
                let indent = leading_whitespace(line);
                // a blank line carries no indentation of its own, matching
                // `indent_block`'s rule — re-indenting one would leave trailing
                // whitespace behind
                prefix = if line[indent.len()..].starts_with(['\n', '\r']) {
                    String::new()
                } else {
                    reindent(indent, source_indent, body_indent)
                };
                cursor = next_line + TextSize::try_from(indent.len()).expect("indent fits u32");
            }
            spans.push((prefix, TextRange::new(cursor, end)));
        }
        spans
    }
}

pub(crate) struct PropertiesPass<'src> {
    source: &'src str,
    written: WrittenNames<'src>,
    bodies: AccessorBodies<'src>,
    min_version: ruff_python_ast::PythonVersion,
    /// a stub is never run, so an abstract property in one has no use for the runtime
    /// helper that reads through to an implementation later in the mro
    is_stub: bool,
}

impl<'src> PropertiesPass<'src> {
    pub(crate) fn new(
        source: &'src str,
        written: WrittenNames<'src>,
        bodies: AccessorBodies<'src>,
        min_version: ruff_python_ast::PythonVersion,
        is_stub: bool,
    ) -> Self {
        Self {
            source,
            written,
            bodies,
            min_version,
            is_stub,
        }
    }
}

/// Whether `func` is the `@<prop>.setter` half of property `prop`.
fn is_setter_of(func: &StmtFunctionDef, prop: &str) -> bool {
    func.decorator_list.iter().any(|dec| match &dec.expression {
        Expr::Attribute(attr) => {
            attr.attr.as_str() == "setter"
                && matches!(attr.value.as_ref(), Expr::Name(name) if name.id.as_str() == prop)
        }
        _ => false,
    })
}

/// Whether `annotation` is the `__field__[T]` inference-context marker the parser
/// puts on an unannotated `field = <init>`. It carries the property's type for ty's
/// benefit only and must not reach the output.
fn is_field_context_marker(annotation: &Expr) -> bool {
    let Expr::Subscript(subscript) = annotation else {
        return false;
    };
    matches!(subscript.value.as_ref(), Expr::Name(name) if name.id.as_str() == "__field__")
}

/// Collects the source ranges of `field` occurrences the parser rewrote to the
/// backing attribute. Such a node is an attribute access whose receiver is a
/// zero-width synthetic `self`, and whose own range is still the `field` token —
/// which is exactly the span the output has to replace.
struct FieldAccessFinder<'a> {
    backing: &'a str,
    edits: Vec<TextRange>,
}

impl<'ast> Visitor<'ast> for FieldAccessFinder<'_> {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::Attribute(attr) = expr
            && attr.attr.as_str() == self.backing
            && matches!(attr.value.as_ref(), Expr::Name(name)
                if name.id.as_str() == "self" && name.range.is_empty())
        {
            self.edits.push(attr.range());
            return;
        }
        ruff_python_ast::visitor::walk_expr(self, expr);
    }
}

/// The backing storage declaration synthesised for a property: an annotation
/// and/or an initialiser, each emitted as a source passthrough.
struct Backing<'a> {
    annotation: Option<&'a Expr>,
    /// the type ty infers for an initialiser declared with no type, written where
    /// `inferred_annotation` writes one for a bare class-body assignment
    inferred: Option<String>,
    value: Option<&'a Expr>,
}

impl Backing<'_> {
    /// the backing field's annotation, after the `: ` it follows
    fn annotation_fragment(&self) -> Option<Fragment> {
        self.annotation
            .map(|annotation| Fragment::Src(annotation.range()))
            .or_else(|| self.inferred.clone().map(Fragment::Lit))
    }
}

/// the leading whitespace of the line `text` starts at
fn leading_whitespace(text: &str) -> &str {
    let line = text.split_once('\n').map_or(text, |(line, _)| line);
    &line[..line.len() - line.trim_start().len()]
}

/// `line_indent` shifted from the accessor suite's indentation to the emitted
/// method body's. A line shallower than the suite (only reachable inside a
/// continuation the string scan did not claim) keeps the body indent rather than
/// going negative.
fn reindent(line_indent: &str, source_indent: &str, body_indent: &str) -> String {
    let extra = line_indent.strip_prefix(source_indent).unwrap_or("");
    format!("{body_indent}{extra}")
}

/// Collects the source ranges of every string-like literal in a body, so a line
/// that begins inside one is never re-indented — its leading whitespace is part
/// of the value.
struct StringSpanFinder {
    spans: Vec<TextRange>,
}

impl<'ast> Visitor<'ast> for StringSpanFinder {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        if matches!(
            expr,
            Expr::StringLiteral(_) | Expr::BytesLiteral(_) | Expr::FString(_) | Expr::TString(_)
        ) {
            self.spans.push(expr.range());
        }
        ruff_python_ast::visitor::walk_expr(self, expr);
    }
}

/// Re-indents a rendered statement to `indent`, leaving blank lines empty.
fn indent_block(rendered: &str, indent: &str) -> String {
    rendered
        .lines()
        .map(|line| {
            if line.trim().is_empty() {
                String::new()
            } else {
                format!("{indent}{line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Renders an accessor body at `indent`. An empty body (only reachable when the
/// accessor itself failed to parse) becomes `...` so the emitted `def` is still
/// syntactically complete.
fn render_body(body: &[Stmt], indent: &str) -> String {
    if body.is_empty() {
        return format!("{indent}...");
    }
    body.iter()
        .map(|stmt| indent_block(render_stmt(stmt).trim_end_matches('\n'), indent))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Where a property's backing-field initialiser can be emitted so each instance
/// gets its own storage.
///
/// A class-body `_x: T = <init>` would share one object across every instance —
/// fatal for the mutable implementation an explicit backing field usually holds
/// (`field: list[int] = []`). The initialiser therefore belongs in `__init__`.
enum InitPlacement<'a> {
    /// The class has no `__init__`; synthesise one ahead of the first property.
    Synthesize,
    /// At the top of an existing `__init__`, which has a body the source wrote.
    Existing(&'a StmtFunctionDef),
    /// Under the body [`init_method`](super::init_method) writes for an `init(...)`
    /// that has none.
    Bodyless(&'a StmtFunctionDef),
    /// In a stub, which is never run: the storage is only declared.
    ClassLevel,
}

/// One `self.<backing>: <ann> = <value>` line, moved out of the class body.
struct BackingAssignment(Vec<Fragment>);

impl PrologueStatement for BackingAssignment {
    fn push(&self, frags: &mut Vec<Fragment>, _indent: &str) {
        frags.extend(self.0.iter().cloned());
    }
}

/// The `__init__` a class runs: the last one its body binds, since the ones ahead of it are its
/// `@overload` signatures.
fn constructor(class: &StmtClassDef) -> Option<&StmtFunctionDef> {
    class.body.iter().rev().find_map(|member| match member {
        Stmt::FunctionDef(func) if func.name.as_str() == "__init__" => Some(func),
        _ => None,
    })
}

/// What the `__init__` that initial values are written in calls its instance, and the names it
/// binds, which would hide what an initial value reads.
struct ConstructorScope {
    receiver: String,
    names: BTreeSet<String>,
}

impl ConstructorScope {
    fn of(init: &StmtFunctionDef) -> Self {
        let parameters = &init.parameters;
        let first = parameters.posonlyargs.iter().chain(&parameters.args).next();
        let receiver = match (first, &parameters.vararg) {
            (Some(first), _) => first.parameter.name.to_string(),
            (None, Some(vararg)) => format!("{}[0]", vararg.name),
            (None, None) => "self".to_owned(),
        };
        let names = parameters
            .iter()
            .map(|parameter| parameter.name().to_string())
            .chain(
                init.body
                    .iter()
                    .flat_map(|stmt| crate::runtime::bindings(stmt).into_keys()),
            )
            .collect();
        Self { receiver, names }
    }

    /// The scope of an `__init__` this pass writes.
    fn synthesized() -> Self {
        Self {
            receiver: "self".to_owned(),
            names: BTreeSet::from(["self".to_owned()]),
        }
    }
}

/// Whether the `__init__` of `class`, which has none of its own, stands in for one that takes
/// arguments: a base's, or the one python passes the arguments of the class's `__new__` to.
fn stands_in_for_a_constructor(class: &StmtClassDef) -> bool {
    !class.bases().is_empty()
        || class.body.iter().any(
            |member| matches!(member, Stmt::FunctionDef(func) if func.name.as_str() == "__new__"),
        )
}

/// The names the lambdas and comprehensions in `value` bind for themselves.
fn names_bound(value: &Expr) -> BTreeSet<&str> {
    struct Bound<'a>(BTreeSet<&'a str>);
    impl<'a> Visitor<'a> for Bound<'a> {
        fn visit_expr(&mut self, expr: &'a Expr) {
            match expr {
                Expr::Name(name) if name.ctx.is_store() => {
                    self.0.insert(name.id.as_str());
                }
                Expr::Lambda(lambda) => {
                    let parameters = lambda.parameters.iter().flat_map(|all| all.iter());
                    self.0
                        .extend(parameters.map(|parameter| parameter.name().as_str()));
                }
                _ => {}
            }
            walk_expr(self, expr);
        }
    }
    let mut bound = Bound(BTreeSet::new());
    bound.visit_expr(value);
    bound.0
}

/// Whether `value` binds a name with `:=` in the scope it stands in, which one in the body of a
/// lambda does not. A label shares the node of a `:=` and binds nothing, as in `A[T=int]` and the named
/// tuple `(x=1)`.
fn binds_a_name(value: &Expr) -> bool {
    struct Bindings(bool);
    impl<'a> Visitor<'a> for Bindings {
        fn visit_expr(&mut self, expr: &'a Expr) {
            match expr {
                Expr::Named(named)
                    if named
                        .target
                        .as_name_expr()
                        .is_some_and(|name| name.ctx.is_store()) =>
                {
                    self.0 = true;
                }
                // the defaults run where the lambda is written
                Expr::Lambda(lambda) => {
                    if let Some(parameters) = &lambda.parameters {
                        self.visit_parameters(parameters);
                    }
                }
                _ => walk_expr(self, expr),
            }
        }
    }
    let mut bindings = Bindings(false);
    bindings.visit_expr(value);
    bindings.0
}

/// The property constructs of `class`, each with the member that is its getter.
fn property_getters(
    class: &StmtClassDef,
) -> impl Iterator<Item = (&StmtFunctionDef, PropertyConstruct)> {
    class.body.iter().filter_map(|member| {
        let getter = member.as_function_def_stmt()?;
        Some((getter, getter.property_construct()?))
    })
}

/// The `init(...)` without a body whose generated body the initial values of `class`'s
/// properties are written in.
pub(crate) fn bodyless_init_with_initial_values(class: &StmtClassDef) -> Option<&StmtFunctionDef> {
    let init = constructor(class).filter(|init| first_body_statement(init).is_none())?;
    property_getters(class)
        .any(|(_, construct)| {
            class.body.iter().any(|member| {
                let stored = match member {
                    Stmt::AnnAssign(assign) => assign.value.is_some(),
                    Stmt::Assign(_) => true,
                    _ => false,
                };
                stored && construct.range.contains(member.range().start())
            })
        })
        .then_some(init)
}

impl PropertiesPass<'_> {
    /// Decides where `class`'s backing-field initialisers can be emitted.
    fn init_placement<'a>(&self, class: &'a StmtClassDef) -> InitPlacement<'a> {
        if self.is_stub {
            return InitPlacement::ClassLevel;
        }
        match constructor(class) {
            None => InitPlacement::Synthesize,
            Some(init) if first_body_statement(init).is_none() => InitPlacement::Bodyless(init),
            Some(init) => InitPlacement::Existing(init),
        }
    }

    /// The value a backing field starts with, as the constructor reads it, and the class-body
    /// statement that goes with it.
    ///
    /// The value is written in the class body and runs in the constructor. One that reads a name
    /// the class body binds, or one the constructor binds as well, would find something else
    /// there, so it becomes a function of the class: `__x_initial = lambda self, A=A: A + 1`.
    fn initial_value(
        &self,
        name: &str,
        value: &Expr,
        written_before: TextSize,
        scope: &ConstructorScope,
        types: &dyn TypeInfo,
        errors: &mut Vec<String>,
    ) -> (Vec<Fragment>, Option<Vec<Fragment>>) {
        let range = parenthesized_value_range(self.source, value.range(), written_before);
        let reads: Vec<_> = names_read(value)
            .into_iter()
            .filter(|name| !name.is_invalid()) // a label, `K` in `(K=1)`, reads nothing
            .collect();
        // each member under the name the class body has it by. only the reads in the value are
        // the source's, which a lowering may wrap in a check
        let members: BTreeMap<&str, String> = reads
            .iter()
            .filter(|read| types.reads_class_scope_binding(read) == Some(true))
            .map(|read| {
                let emitted = types
                    .class_body_member_name(read)
                    .unwrap_or_else(|| read.id.to_string());
                (read.id.as_str(), emitted)
            })
            .collect();
        // a scope nested in the class body doesn't see its names, and would see the parameter,
        // unless it binds the name itself
        let bound = names_bound(value);
        if let Some(read) = reads.iter().find(|read| {
            members.contains_key(read.id.as_str())
                && !bound.contains(read.id.as_str())
                && types.reads_class_scope_binding(read) != Some(true)
        }) {
            errors.push(format!(
                "the initial value of a property reads `{0}` both as a member of the class and, in \
                 a function or comprehension, as a name from outside it. rename one of them",
                read.id
            ));
        }
        let hidden = reads
            .iter()
            .any(|read| scope.names.contains(read.id.as_str()));
        if members.is_empty() && !hidden {
            return (vec![Fragment::Src(range)], None);
        }
        let mut function = vec![
            Fragment::Lit(format!("{name} = ")),
            Fragment::Function("lambda".to_owned(), FunctionRecord::Helper),
            Fragment::Lit(format!(" {}", self.written.fresh("_by_self"))),
        ];
        for member in members.into_values() {
            function.push(Fragment::Lit(format!(", {member}={member}")));
        }
        function.push(Fragment::Lit(": ".to_owned()));
        function.push(if range == value.range() {
            Fragment::Operand(Operand::value(value))
        } else {
            Fragment::Src(range)
        });
        let call = Fragment::Lit(format!("{}.{name}()", scope.receiver));
        (vec![call], Some(function))
    }

    fn process_class(&self, class: &StmtClassDef, types: &dyn TypeInfo, ctx: &mut PassContext) {
        let placement = self.init_placement(class);
        let scope = match placement {
            InitPlacement::Existing(init) | InitPlacement::Bodyless(init) => {
                ConstructorScope::of(init)
            }
            InitPlacement::Synthesize | InitPlacement::ClassLevel => {
                ConstructorScope::synthesized()
            }
        };
        // assignment templates for every backing field whose initialiser moved into
        // `__init__`, in class-body order
        let mut moved: Vec<BackingAssignment> = Vec::new();
        // each construct's replacement, held back until the constructor is known:
        // a synthesised `__init__` has to be prepended *inside* the first
        // construct's template, because the driver absorbs a zero-width insertion
        // sharing a template's start rather than emitting it alongside
        let mut pending: Vec<(TextRange, Vec<Fragment>)> = Vec::new();

        for (getter, construct) in property_getters(class) {
            // `static let` lowers to the runtime's `_by_static_property` rather than to `property`
            let PropertyConstruct {
                range: construct,
                is_static,
            } = construct;
            let prop = getter.name.as_str();
            // modifier keywords written ahead of the declaration compose with the
            // property. the getter's name node keeps the declaration name's real
            // source range, so the prefix is the span before it
            let prefix = TextRange::new(construct.start(), getter.name.range().start());
            let modifiers: Vec<&str> = word_token_ranges(self.source, prefix)
                .map(|word| &self.source[word])
                .collect();
            let has = |word: &str| modifiers.contains(&word);
            // a visibility keyword renames the property the way it renames any
            // member, and decides the name of its storage
            let visibility = if has("private") {
                MemberVisibility::Private
            } else if has("protected") {
                MemberVisibility::Protected
            } else {
                MemberVisibility::Public
            };
            let emitted = visibility_rename(prop, visibility.name_prefix())
                .unwrap_or_else(|| prop.to_owned());
            let backing_name = property_backing_name(prop, visibility);

            // the setter and backing field the parser synthesised for *this*
            // construct carry ranges inside its span, which keeps a same-named
            // hand-written member elsewhere in the class from being picked up
            let within = |range: TextRange| {
                range.start() >= construct.start() && range.start() <= construct.end()
            };

            let setter = class.body.iter().find_map(|m| match m {
                Stmt::FunctionDef(func)
                    if func.name.as_str() == prop
                        && is_setter_of(func, prop)
                        && within(func.range()) =>
                {
                    Some(func)
                }
                _ => None,
            });
            let backing = class.body.iter().find_map(|m| match m {
                Stmt::AnnAssign(assign)
                    if within(assign.range())
                        && matches!(assign.target.as_ref(), Expr::Name(name) if name.id.as_str() == backing_name) =>
                {
                    // an `__field__[T]` annotation is only an inference-context
                    // marker for ty; the storage is emitted unannotated
                    let annotation = (!is_field_context_marker(&assign.annotation))
                        .then_some(assign.annotation.as_ref());
                    Some(Backing {
                        annotation,
                        inferred: None,
                        value: assign.value.as_deref(),
                    })
                }
                Stmt::Assign(assign)
                    if within(assign.range())
                        && matches!(assign.targets.first(), Some(Expr::Name(name)) if name.id.as_str() == backing_name) =>
                {
                    // a declaration with no type is a bare class-body assignment to ty,
                    // which gets the type ty infers for it where a class body's
                    // annotations mean nothing more than a type
                    let inferred = (!types.class_body_annotation_is_semantic(class))
                        .then(|| types.inferred_annotation(&assign.value, self.min_version))
                        .flatten()
                        .map(|synthesized| {
                            ctx.type_only_imports
                                .extend(synthesized.modules.iter().cloned());
                            ctx.required_imports
                                .extend(synthesized.typing_imports_in(self.written));
                            synthesized.annotation_in(self.written, ctx.annotations_evaluated)
                        });
                    Some(Backing {
                        annotation: None,
                        inferred,
                        value: Some(assign.value.as_ref()),
                    })
                }
                _ => None,
            });

            let indent = line_indent(self.source, construct.start()).to_owned();
            let body_indent = format!("{indent}    ");

            // these decorators sit *under* `@property` / `@<name>.setter` so they
            // apply to the accessor function itself, which is what type checkers
            // expect
            let is_abstract = has("abstract");

            let mut accessor_decorators = String::new();
            for (written_by, module, name) in [
                (is_abstract, "abc", "abstractmethod"),
                (has("override"), "typing", "override"),
                (has("final"), "typing", "final"),
            ] {
                if written_by {
                    ctx.required_imports
                        .push(self.written.import_from(module, &[name]));
                    let _ = write!(
                        accessor_decorators,
                        "@{}\n{indent}",
                        self.written.imported(module, name)
                    );
                }
            }

            let mut frags: Vec<Fragment> = Vec::new();

            // backing storage. an initialiser moves into `__init__` so each
            // instance gets its own object; the bare declaration (a `late field`,
            // with no initialiser) stays class-level, where it creates no runtime
            // attribute at all and only declares the type
            if let Some(backing) = &backing {
                let moves =
                    backing.value.is_some() && !matches!(placement, InitPlacement::ClassLevel);
                if moves {
                    let mut assign =
                        vec![Fragment::Lit(format!("{}.{backing_name}", scope.receiver))];
                    if let Some(annotation) = backing.annotation_fragment() {
                        assign.push(Fragment::Lit(": ".to_owned()));
                        assign.push(annotation);
                    }
                    if let Some(value) = backing.value {
                        // the checker reads the name a `:=` binds as a member of the class,
                        // which a value that runs in the constructor can't make it
                        if binds_a_name(value) {
                            ctx.errors.push(format!(
                                "the initial value of the property `{prop}` cannot use `:=`, \
                                 since it runs once for each instance"
                            ));
                        }
                        // the last thing written ahead of the value, bar its own parentheses
                        let written_before = backing
                            .annotation
                            .map(|annotation| annotation.range().end())
                            .filter(|end| *end <= value.range().start())
                            .map_or(construct.start(), |end| end.max(construct.start()));
                        let (value, function) = self.initial_value(
                            // the storage of another property is named the same way
                            &self
                                .written
                                .fresh_outside(&format!("__{prop}_initial"), |name| {
                                    self.written.taken(name.trim_start_matches('_'))
                                }),
                            value,
                            written_before,
                            &scope,
                            types,
                            &mut ctx.errors,
                        );
                        assign.push(Fragment::Lit(" = ".to_owned()));
                        assign.extend(value);
                        if let Some(function) = function {
                            frags.extend(function);
                            frags.push(Fragment::Lit(format!("\n{indent}")));
                        }
                    }
                    moved.push(BackingAssignment(assign));
                } else {
                    frags.push(Fragment::Lit(backing_name.clone()));
                    if let Some(annotation) = backing.annotation_fragment() {
                        frags.push(Fragment::Lit(": ".to_owned()));
                        frags.push(annotation);
                    }
                    if let Some(value) = backing.value {
                        frags.push(Fragment::Lit(" = ".to_owned()));
                        frags.push(Fragment::Src(value.range()));
                    }
                    frags.push(Fragment::Lit(format!("\n{indent}")));
                }
            }

            // getter. a `static` property is a descriptor taking the owning class
            // rather than a `property` taking an instance
            let (decorator, receiver) = if is_static {
                ctx.runtime.insert(crate::runtime::STATIC_PROPERTY);
                ("_by_static_property".to_owned(), "cls")
            } else {
                (self.written.builtin("property"), "self")
            };
            // an abstract property reads through to an implementation later in the mro,
            // which takes the helper wrapping the whole property
            let abstract_helper = if is_abstract && !self.is_stub {
                ctx.runtime.insert(crate::runtime::ABSTRACT);
                format!("@{}\n{indent}", crate::runtime::ABSTRACT.name())
            } else {
                String::new()
            };
            frags.push(Fragment::Lit(format!(
                "{abstract_helper}@{decorator}\n{indent}{accessor_decorators}def "
            )));
            frags.push(Fragment::Function(emitted.clone(), accessor_record(getter)));
            frags.push(Fragment::Lit(format!("({receiver})")));
            if let Some(returns) = &getter.returns {
                frags.push(Fragment::Lit(" -> ".to_owned()));
                frags.push(Fragment::Src(returns.range()));
            }
            // an abstract accessor declares a shape, not an implementation, and is what runs
            // when nothing later in the mro implements it, so like a bodyless `abstract def` it
            // raises. a stub is never run
            let abstract_body = if self.is_stub {
                "..."
            } else {
                "raise NotImplementedError"
            };
            if is_abstract {
                frags.push(Fragment::Lit(format!(": {abstract_body}")));
            } else {
                frags.push(Fragment::Lit(":\n".to_owned()));
                frags.extend(
                    self.bodies
                        .fragments(getter, &body_indent, &backing_name, ctx),
                );
            }

            // setter
            if let Some(setter) = setter {
                frags.push(Fragment::Lit(format!(
                    "\n{indent}@{emitted}.setter\n{indent}{accessor_decorators}def "
                )));
                frags.push(Fragment::Function(emitted, accessor_record(setter)));
                frags.push(Fragment::Lit("(self".to_owned()));
                // the value parameter follows the synthetic `self`
                if let Some(value_param) = setter.parameters.args.get(1) {
                    frags.push(Fragment::Lit(format!(", {}", value_param.parameter.name)));
                    if let Some(annotation) = &value_param.parameter.annotation {
                        frags.push(Fragment::Lit(": ".to_owned()));
                        frags.push(Fragment::Src(annotation.range()));
                    }
                }
                if is_abstract {
                    frags.push(Fragment::Lit(format!(") -> None: {abstract_body}")));
                } else {
                    frags.push(Fragment::Lit(") -> None:\n".to_owned()));
                    frags.extend(
                        self.bodies
                            .fragments(setter, &body_indent, &backing_name, ctx),
                    );
                }
            }

            pending.push((construct, frags));
        }

        if moved.is_empty() {
            ctx.template_edits.extend(pending);
            return;
        }
        match placement {
            // prepend the constructor inside the first construct's own
            // replacement — the driver absorbs a separate insertion here
            InitPlacement::Synthesize => {
                if let Some((first, frags)) = pending.first_mut() {
                    let indent = line_indent(self.source, first.start()).to_owned();
                    let body_indent = format!("{indent}    ");
                    let stands_in = stands_in_for_a_constructor(class);
                    let signature = if stands_in {
                        "(self, *_by_args, **_by_kwargs) -> None:"
                    } else {
                        "(self) -> None:"
                    };
                    let mut head = vec![
                        Fragment::Lit("def ".to_owned()),
                        Fragment::Function("__init__".to_owned(), FunctionRecord::Helper),
                        Fragment::Lit(signature.to_owned()),
                    ];
                    if stands_in {
                        let inherited = crate::runtime::INHERITED_INIT;
                        ctx.runtime.insert(inherited);
                        // zero-argument `super()` only works under the name `super`
                        let base = match self.written.builtin("super") {
                            name if name == "super" => "super()".to_owned(),
                            name => format!("{name}(__class__, self)"),
                        };
                        moved.push(BackingAssignment(vec![Fragment::Lit(format!(
                            "{}({base}.__init__, self, _by_args, _by_kwargs)",
                            inherited.name()
                        ))]));
                    }
                    append_statements(&mut head, &moved, &body_indent);
                    head.push(Fragment::Lit(format!("\n{indent}")));
                    head.append(frags);
                    *frags = head;
                }
            }
            // the `init_method` pass writes its `let`-parameter self-assignments at the same
            // offset and runs earlier, so those land first — matching the documented order
            InitPlacement::Existing(init) => {
                ctx.template_edits.extend(
                    body_prologue(self.source, init, &moved)
                        .into_iter()
                        .flatten()
                        .map(|(at, frags)| (TextRange::empty(at), frags)),
                );
            }
            InitPlacement::Bodyless(init) => {
                let indent = line_indent(self.source, init.range().start());
                let mut frags = Vec::new();
                append_statements(&mut frags, &moved, &format!("{indent}    "));
                ctx.template_edits
                    .push((TextRange::empty(init.range().end()), frags));
            }
            InitPlacement::ClassLevel => {}
        }
        ctx.template_edits.extend(pending);
    }
}

/// what the function an accessor of a property is written as stands for: the block the author
/// wrote for it, which belongs to the property, or, for one the parser synthesized, which has no
/// body of the author's, a function of the transpiler's own
pub(super) fn accessor_record(accessor: &StmtFunctionDef) -> FunctionRecord {
    match accessor.body.first() {
        Some(first) if !first.range().is_empty() => FunctionRecord::Block {
            of: accessor.name.range(),
        },
        _ => FunctionRecord::Helper,
    }
}

/// Appends each statement on a line of its own at `indent`.
fn append_statements(out: &mut Vec<Fragment>, statements: &[BackingAssignment], indent: &str) {
    for statement in statements {
        out.push(Fragment::Lit(format!("\n{indent}")));
        statement.push(out, indent);
    }
}

impl TypeAwarePass for PropertiesPass<'_> {
    /// an accessor block it replaces is written as the `@property` members the parser
    /// synthesized, with the modifiers as their decorators and the declared type — or,
    /// for a declaration with none, the type ty infers — as the backing field's annotation
    fn subsumes(&self) -> &'static [super::ast_driver::Lowering] {
        &[
            super::ast_driver::Lowering::Modifiers,
            super::ast_driver::Lowering::InferredAnnotation,
        ]
    }

    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        let mut finder = ClassFinder {
            classes: Vec::new(),
        };
        for stmt in stmts {
            finder.visit_stmt(stmt);
        }
        for class in finder.classes {
            self.process_class(class, types, ctx);
        }
    }
}

/// Collects every class in the module, at any nesting depth.
struct ClassFinder<'a> {
    classes: Vec<&'a StmtClassDef>,
}

impl<'ast> Visitor<'ast> for ClassFinder<'ast> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let Stmt::ClassDef(class) = stmt {
            // an `extension` body's members belong to the extension lowering, which
            // replaces the whole block. this pass's template edits inside that span
            // are dropped as contained, but its side channels (`required_imports`,
            // the `private` renames) are not — so skip the body outright rather than
            // emit a helper nothing ends up referencing
            if class.is_extension() {
                return;
            }
            self.classes.push(class);
        }
        walk_stmt(self, stmt);
    }
}

#[cfg(test)]
mod tests {
    use crate::{Config, transpile};
    use indoc::indoc;

    fn check(input: &str, expected: &str) {
        assert_eq!(transpile(input, &Config::test_default()).unwrap(), expected);
    }

    /// a value written across lines is held together by its grouping parentheses,
    /// and an expression's range stops inside them. passing that range through
    /// dropped both — which threw the `return` away with them for a value that is
    /// not a conditional, so the getter silently answered `None`, and produced a
    /// bare `if` line for one that is
    #[test]
    fn a_parenthesized_accessor_value_keeps_its_parentheses() {
        check(
            indoc! {"
                class Reading:
                    var total: float
                    let tripled: float
                        get() = (
                            self.total
                            + self.total
                        )
                    let each: float
                        get() = (
                            self.total
                            if self.total > 0
                            else 0.0
                        )
                    let sameline: float
                        get() = (self.total
                                 + self.total)
                    let continued: float
                        get() = \\
                            (
                                self.total
                            )
            "},
            indoc! {"
                from ty_extensions import JustFloat
                class Reading:
                    total: JustFloat
                    @property
                    def tripled(self) -> JustFloat:
                        return (
                            self.total
                            + self.total
                        )
                    @property
                    def each(self) -> JustFloat:
                        return (
                            self.total
                            if self.total > 0
                            else 0.0
                        )
                    @property
                    def sameline(self) -> JustFloat:
                        return (self.total
                                 + self.total)
                    @property
                    def continued(self) -> JustFloat:
                        return (
                                self.total
                            )
            "},
        );
    }

    /// an accessor body's statements sit at the suite's indent, which is deeper
    /// than the emitted method body's. every line has to shift by the difference
    /// — passing a compound statement through verbatim left its nested lines at
    /// the source column, which is invalid python (or silently over-nested)
    #[test]
    fn a_compound_accessor_body_is_reindented() {
        check(
            indoc! {"
                class Tag:
                    var attrs: dict[str, str] = {}
                    var id: str?
                        get() = self.attrs.get(\"id\")
                        set(value):
                            if value:
                                self.attrs[\"id\"] = value
                            else:
                                self.attrs.pop(\"id\")
            "},
            indoc! {"
                class Tag:
                    attrs: dict[str, str] = {}
                    @property
                    def id(self) -> str | None:
                        return self.attrs.get(\"id\")
                    @id.setter
                    def id(self, value: str | None) -> None:
                        if value:
                            self.attrs[\"id\"] = value
                        else:
                            self.attrs.pop(\"id\")
            "},
        );
    }

    /// the continuation lines of a multi-line string are part of its value, so
    /// the re-indent must step over them
    #[test]
    fn a_multiline_string_in_an_accessor_keeps_its_value() {
        let out = transpile(
            indoc! {"
                class Doc:
                    var text: str
                        get():
                            if True:
                                return \"\"\"one
                    two
                        three\"\"\"
                            return \"\"
                        set(value): print(value)
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("            return \"\"\"one\n    two\n        three\"\"\"\n"),
            "got:\n{out}"
        );
    }

    /// a suite written on the accessor's line is a body like any other, not the
    /// value of a `get() = <expr>` accessor: it has no `return` to add
    #[test]
    fn a_getter_suite_on_the_accessor_line_is_a_body() {
        check(
            indoc! {"
                class A:
                    let n: None
                        get(): pass

                class B:
                    let v: int = 0
                        get(): return field
            "},
            indoc! {"
                class A:
                    @property
                    def n(self) -> None:
                        pass

                class B:
                    def __init__(self) -> None:
                        self.__v: int = 0
                    @property
                    def v(self) -> int:
                        return self.__v
            "},
        );
    }

    /// every statement of a suite on the accessor's line is emitted, each on a
    /// line of its own
    #[test]
    fn a_suite_on_the_accessor_line_keeps_every_statement() {
        check(
            indoc! {"
                class A:
                    var v: int = 0
                        get() = field
                        set(value): checked = abs(value); field = checked
            "},
            indoc! {"
                class A:
                    def __init__(self) -> None:
                        self.__v: int = 0
                    @property
                    def v(self) -> int:
                        return self.__v
                    @v.setter
                    def v(self, value: int) -> None:
                        checked = abs(value)
                        self.__v = checked
            "},
        );
    }

    /// the design doc's motivating example
    #[test]
    fn stored_var_property() {
        check(
            indoc! {"
                class Person:
                    var age: int = 0
                        get() = field
                        set(value):
                            assert value >= 0
                            field = value
            "},
            indoc! {"
                class Person:
                    def __init__(self) -> None:
                        self.__age: int = 0
                    @property
                    def age(self) -> int:
                        return self.__age
                    @age.setter
                    def age(self, value: int) -> None:
                        assert value >= 0
                        self.__age = value
            "},
        );
    }

    /// a declaration with no type gives the backing field the type ty infers for it, as a
    /// bare class-body assignment gets one
    #[test]
    fn an_untyped_property_backing_field_takes_the_inferred_type() {
        check(
            indoc! {"
                class Counter:
                    var count = 0
                        get() = field
                        set(value):
                            field = value
            "},
            indoc! {"
                class Counter:
                    def __init__(self) -> None:
                        self.__count: int = 0
                    @property
                    def count(self):
                        return self.__count
                    @count.setter
                    def count(self, value) -> None:
                        self.__count = value
            "},
        );
    }

    /// an accessor that never mentions `field` is computed — no backing storage
    #[test]
    fn computed_property() {
        check(
            indoc! {"
                class Rect:
                    let area: int
                        get() = self.w * self.h
            "},
            indoc! {"
                class Rect:
                    @property
                    def area(self) -> int:
                        return self.w * self.h
            "},
        );
    }

    /// `static let` is a class-level computed property: python has no such thing,
    /// so it lowers to a descriptor emitted into the preamble
    #[test]
    fn static_property_lowers_to_a_descriptor() {
        check(
            indoc! {"
                class Config:
                    static let name: str
                        get() = \"config\"
            "},
            indoc! {"
                class _by_static_property:
                    def __init__(self, fget):
                        self._fget = fget
                    def __get__(self, instance, owner=None):
                        return self._fget(owner if owner is not None else type(instance))

                class Config:
                    @_by_static_property
                    def name(cls) -> str:
                        return \"config\"
            "},
        );
    }

    /// an explicit `field:` declaration decouples the storage type from the
    /// property's public type
    #[test]
    fn explicit_backing_field() {
        check(
            indoc! {"
                class Bag:
                    let items: Sequence[int]
                        field: list[int] = []
                        get() = field
            "},
            indoc! {"
                from typing import Sequence
                class Bag:
                    def __init__(self) -> None:
                        self.__items: list[int] = []
                    @property
                    def items(self) -> Sequence[int]:
                        return self.__items
            "},
        );
    }

    /// `var` with only a getter gains a pass-through setter
    #[test]
    fn var_get_only_gains_passthrough_setter() {
        check(
            indoc! {"
                class A:
                    var x: int = 0
                        get() = field
            "},
            indoc! {"
                class A:
                    def __init__(self) -> None:
                        self.__x: int = 0
                    @property
                    def x(self) -> int:
                        return self.__x
                    @x.setter
                    def x(self, value: int) -> None:
                        self.__x = value
            "},
        );
    }

    /// a backing initialiser is injected into an existing constructor rather than
    /// a synthesized one, ahead of the user's own statements
    #[test]
    fn backing_field_injected_into_existing_init() {
        check(
            indoc! {"
                class A:
                    def __init__(self, n: int):
                        self.n = n

                    var x: int = 0
                        get() = field
            "},
            indoc! {"
                class A:
                    def __init__(self, n: int):
                        self.__x: int = 0
                        self.n = n

                    @property
                    def x(self) -> int:
                        return self.__x
                    @x.setter
                    def x(self, value: int) -> None:
                        self.__x = value
            "},
        );
    }

    /// two properties share one synthesized constructor, in declaration order
    #[test]
    fn multiple_backing_fields_share_one_constructor() {
        check(
            indoc! {"
                class A:
                    var x: int = 0
                        get() = field
                    var y: str = \"\"
                        get() = field
            "},
            indoc! {"
                class A:
                    def __init__(self) -> None:
                        self.__x: int = 0
                        self.__y: str = \"\"
                    @property
                    def x(self) -> int:
                        return self.__x
                    @x.setter
                    def x(self, value: int) -> None:
                        self.__x = value
                    @property
                    def y(self) -> str:
                        return self.__y
                    @y.setter
                    def y(self, value: str) -> None:
                        self.__y = value
            "},
        );
    }

    /// the body an `init(...)` without one gets is where the initial value goes
    #[test]
    fn an_initial_value_goes_in_the_body_of_a_bodyless_init() {
        check(
            indoc! {"
                class A:
                    init(self, let a: int)
                    var x: int = 0
                        get() = field
            "},
            indoc! {"
                class A:
                    def __init__(self, a: int):
                        self.a: int = a
                        self.__x: int = 0
                    @property
                    def x(self) -> int:
                        return self.__x
                    @x.setter
                    def x(self, value: int) -> None:
                        self.__x = value
            "},
        );
    }

    /// a `\` that joins the lines the modifiers are on is not one of them
    #[test]
    fn modifiers_on_lines_of_their_own_are_read_as_on_one() {
        let lowered = |separator: &str| {
            transpile(
                &format!(
                    "class A:\n    private{separator}var{separator}x: int = 0\n        get() = field\n"
                ),
                &Config::test_default(),
            )
            .unwrap()
        };
        let on_one_line = lowered(" ");
        assert!(on_one_line.contains("def __x(self)"), "{on_one_line}");
        assert_eq!(lowered(" \\\n    "), on_one_line);
        assert_eq!(lowered("\\\n    "), on_one_line);
    }

    /// an `init()` that would otherwise be written as `...`
    #[test]
    fn an_initial_value_is_the_body_of_an_empty_init() {
        check(
            indoc! {"
                class A:
                    init()
                    var x: int = 0
                        get() = field
            "},
            indoc! {"
                class A:
                    def __init__(self):
                        self.__x: int = 0
                    @property
                    def x(self) -> int:
                        return self.__x
                    @x.setter
                    def x(self, value: int) -> None:
                        self.__x = value
            "},
        );
    }

    /// a body on the clause's line moves to a line of its own
    #[test]
    fn an_initial_value_goes_ahead_of_a_one_line_body() {
        check(
            indoc! {"
                class A:
                    def __init__(self): ...
                    var x: int = 0
                        get() = field
            "},
            indoc! {"
                class A:
                    def __init__(self): 
                        self.__x: int = 0
                        ...
                    @property
                    def x(self) -> int:
                        return self.__x
                    @x.setter
                    def x(self, value: int) -> None:
                        self.__x = value
            "},
        );
    }

    /// a docstring stays the first statement of the constructor
    #[test]
    fn an_initial_value_follows_the_docstring() {
        check(
            indoc! {"
                class A:
                    def __init__(self):
                        'doc'
                        self.n = 1
                    var x: int = 0
                        get() = field
            "},
            indoc! {"
                class A:
                    def __init__(self):
                        'doc'
                        self.__x: int = 0
                        self.n = 1
                    @property
                    def x(self) -> int:
                        return self.__x
                    @x.setter
                    def x(self, value: int) -> None:
                        self.__x = value
            "},
        );
    }

    /// the signatures ahead of an overloaded constructor never run
    #[test]
    fn an_initial_value_goes_in_the_implementation_of_an_overload() {
        check(
            indoc! {"
                from typing import overload
                class A:
                    @overload
                    def __init__(self, n: int): ...
                    @overload
                    def __init__(self, n: str): ...
                    def __init__(self, n: object):
                        self.n = n
                    var x: int = 0
                        get() = field
            "},
            indoc! {"
                from typing import overload
                class A:
                    @overload
                    def __init__(self, n: int): ...
                    @overload
                    def __init__(self, n: str): ...
                    def __init__(self, n: object):
                        self.__x: int = 0
                        self.n = n
                    @property
                    def x(self) -> int:
                        return self.__x
                    @x.setter
                    def x(self, value: int) -> None:
                        self.__x = value
            "},
        );
    }

    /// the constructor a class inherits still runs, with the arguments of the call
    #[test]
    fn a_synthesized_constructor_runs_the_inherited_one() {
        let out = crate::transpile(
            "class A(int):\n    var x: int = 0\n        get() = field\n",
            &crate::Config::test_default(),
        )
        .unwrap();
        let expected = "    def __init__(self, *_by_args, **_by_kwargs) -> None:\n        \
                        self.__x: int = 0\n        \
                        _by_inherited_init(super().__init__, self, _by_args, _by_kwargs)\n";
        assert!(out.contains(expected), "got:\n{out}");
    }

    /// a value that reads a member of the class runs where the class body's names are still
    /// known
    #[test]
    fn an_initial_value_that_reads_a_member_is_a_function_of_the_class() {
        check(
            indoc! {"
                class A:
                    LIMIT = 10
                    let x: int = LIMIT
                        get() = field
            "},
            indoc! {"
                class A:
                    LIMIT: int = 10
                    def __init__(self) -> None:
                        self.__x: int = self.__x_initial()
                    __x_initial = lambda _by_self, LIMIT=LIMIT: LIMIT
                    @property
                    def x(self) -> int:
                        return self.__x
            "},
        );
    }

    /// the lambda's parameter would hide the module's `LIMIT` from the comprehension
    #[test]
    fn a_value_that_reads_a_name_in_two_scopes_is_refused() {
        let refused = crate::transpile(
            "LIMIT = 1\nclass A:\n    LIMIT = 3\n    var x: list[int] = [LIMIT for _ in range(LIMIT)]\n        \
             get() = field\n",
            &crate::Config::test_default(),
        )
        .unwrap_err();
        assert!(
            refused.contains("reads `LIMIT` both as a member"),
            "{refused}"
        );
    }

    #[test]
    fn an_initial_value_that_binds_a_name_is_refused() {
        let refused = crate::transpile(
            "class A:\n    var x: int = (k := 3)\n        get() = field\n",
            &crate::Config::test_default(),
        )
        .unwrap_err();
        assert!(
            refused.contains("the property `x` cannot use `:=`"),
            "{refused}"
        );
    }

    /// a label has the node of a `:=`, and binds nothing
    #[test]
    fn an_initial_value_with_a_label_is_kept() {
        for value in ["(a=1, b=2)", "Box[T=int]", "[Box[T=int]()]"] {
            let kept = crate::transpile(
                &format!(
                    "class Box[T]: ...\nclass A:\n    var x: object = {value}\n        get() = field\n"
                ),
                &crate::Config::test_default(),
            );
            assert!(kept.is_ok(), "`{value}`: {kept:?}");
        }
        for value in ["(a=(k := 3), b=2)", "(lambda f=(k := 3): f)()"] {
            let refused = crate::transpile(
                &format!("class A:\n    var x: object = {value}\n        get() = field\n"),
                &crate::Config::test_default(),
            )
            .unwrap_err();
            assert!(
                refused.contains("the property `x` cannot use `:=`"),
                "`{value}`: {refused}"
            );
        }
    }

    /// `private` renames the property to the `__x` python mangles, moves its
    /// storage to `__x_field`, and renames the in-class accesses with it
    #[test]
    fn private_property_is_renamed() {
        check(
            indoc! {"
                class A:
                    private var x: int = 0
                        get() = field
                        set(value):
                            field = value

                    def bump(self):
                        self.x = self.x + 1
            "},
            indoc! {"
                class A:
                    def __init__(self) -> None:
                        self.__x_field: int = 0
                    @property
                    def __x(self) -> int:
                        return self.__x_field
                    @__x.setter
                    def __x(self, value: int) -> None:
                        self.__x_field = value

                    def bump(self):
                        self._A__x = self._A__x + 1
            "},
        );
    }

    /// `protected` renames the property to `_x`, whose storage keeps the
    /// ordinary `__x`
    #[test]
    fn protected_property_is_renamed() {
        check(
            indoc! {"
                class A:
                    protected var x: int = 0
                        get() = field
                        set(value):
                            field = value

                    def bump(self):
                        self.x = self.x + 1
            "},
            indoc! {"
                class A:
                    def __init__(self) -> None:
                        self.__x: int = 0
                    @property
                    def _x(self) -> int:
                        return self.__x
                    @_x.setter
                    def _x(self, value: int) -> None:
                        self.__x = value

                    def bump(self):
                        self._x = self._x + 1
            "},
        );
    }

    /// `private` composes with `let`: a read-only private property, getter only
    #[test]
    fn private_let_property() {
        check(
            indoc! {"
                class A:
                    private let n: int
                        field: int = 5

                    def f(self):
                        return self.n
            "},
            indoc! {"
                class A:
                    def __init__(self) -> None:
                        self.__n_field: int = 5
                    @property
                    def __n(self) -> int:
                        return self.__n_field

                    def f(self):
                        return self._A__n
            "},
        );
    }

    /// a same-named attribute on another object is not a property access, so it
    /// keeps its name
    #[test]
    fn private_rename_only_touches_the_receiver() {
        check(
            indoc! {"
                class A:
                    private var x: int = 0
                        get() = field

                    def f(self, other):
                        return other.x + self.x
            "},
            indoc! {"
                class A:
                    def __init__(self) -> None:
                        self.__x_field: int = 0
                    @property
                    def __x(self) -> int:
                        return self.__x_field
                    @__x.setter
                    def __x(self, value: int) -> None:
                        self.__x_field = value

                    def f(self, other):
                        return other.x + self._A__x
            "},
        );
    }

    /// a basedpython construct inside an accessor body is lowered like anywhere
    /// else: the body is passed through as source, so a sibling pass's rewrite
    /// survives. `super.a` left un-lowered is still *valid* python, so nothing
    /// downstream would have caught it — it just raised at runtime
    #[test]
    fn accessor_body_composes_with_other_lowerings() {
        check(
            indoc! {"
                class A:
                    let a: int
                        get() = 1

                class B(A):
                    override let a
                        get() = super.a + 1
            "},
            indoc! {"
                from typing_extensions import override
                class A:
                    @property
                    def a(self) -> int:
                        return 1

                class B(A):
                    @property
                    @override
                    def a(self):
                        return super().a + 1
            "},
        );
    }

    /// the same for a block-bodied accessor, whose statements are re-indented to the
    /// method body without disturbing anything inside them
    #[test]
    fn block_accessor_body_composes_with_other_lowerings() {
        check(
            indoc! {"
                class A:
                    var v: int? = None
                        get():
                            return field
                        set(value):
                            field = value ?? 0
            "},
            indoc! {"
                class A:
                    def __init__(self) -> None:
                        self.__v: int | None = None
                    @property
                    def v(self) -> int | None:
                        return self.__v
                    @v.setter
                    def v(self, value: int | None) -> None:
                        self.__v = value if value is not None else 0
            "},
        );
    }

    /// a plain declaration with no accessor block keeps its class-attribute
    /// lowering — properties only appear when accessors are asked for
    #[test]
    fn plain_declarations_unchanged() {
        check(
            indoc! {"
                class Point:
                    var y: int = 0
            "},
            indoc! {"
                class Point:
                    y: int = 0
            "},
        );
    }

    /// `override` lands on both accessors, under `@property` / `@x.setter` so it
    /// applies to the accessor function itself
    #[test]
    fn override_modifier_decorates_both_accessors() {
        check(
            indoc! {"
                class Child:
                    override var age: int = 0
                        get() = field
                        set(value):
                            field = value
            "},
            indoc! {"
                from typing_extensions import override
                class Child:
                    def __init__(self) -> None:
                        self.__age: int = 0
                    @property
                    @override
                    def age(self) -> int:
                        return self.__age
                    @age.setter
                    @override
                    def age(self, value: int) -> None:
                        self.__age = value
            "},
        );
    }

    /// `final` marks the property; the declared type survives the `__final__`
    /// marker the modifier chain swaps in, and no `Final` annotation is emitted
    #[test]
    fn final_modifier_keeps_the_declared_type() {
        check(
            indoc! {"
                class F:
                    final var x: int = 0
                        get() = field
            "},
            indoc! {"
                from typing import final
                class F:
                    def __init__(self) -> None:
                        self.__x: int = 0
                    @property
                    @final
                    def x(self) -> int:
                        return self.__x
                    @x.setter
                    @final
                    def x(self, value: int) -> None:
                        self.__x = value
            "},
        );
    }

    /// an abstract property declares a shape: `@abstractmethod`, and a body that raises
    #[test]
    fn abstract_property_is_bodyless() {
        let out = transpile(
            indoc! {"
                class Shape:
                    abstract let area: int
                        get() = field
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains(indoc! {"
                class Shape:
                    __area: int
                    @_by_abstract
                    @property
                    @abstractmethod
                    def area(self) -> int: raise NotImplementedError
            "}) && out.contains("def _by_abstract(member):"),
            "{out}"
        );
    }

    /// `late var` defers initialisation: a bare class-level annotation, and
    /// no `Optional` in sight
    #[test]
    fn late_var_is_a_bare_annotation() {
        check(
            indoc! {"
                class Loader:
                    late var handle: str
            "},
            indoc! {"
                class Loader:
                    handle: str
            "},
        );
    }

    /// `late field` gives the backing storage no initialiser at all — not even
    /// the property's own
    #[test]
    fn late_backing_field_has_no_initialiser() {
        check(
            indoc! {"
                class Bag:
                    let items: list[int]
                        late field: list[int]
                        get() = field
            "},
            indoc! {"
                class Bag:
                    __items: list[int]
                    @property
                    def items(self) -> list[int]:
                        return self.__items
            "},
        );
    }

    /// a block-bodied getter keeps its statements, re-indented under the `def`
    #[test]
    fn block_bodied_getter() {
        check(
            indoc! {"
                class A:
                    let label: str
                        get():
                            prefix = \"x\"
                            return prefix + self.name
            "},
            indoc! {"
                class A:
                    @property
                    def label(self) -> str:
                        prefix = \"x\"
                        return prefix + self.name
            "},
        );
    }
}
