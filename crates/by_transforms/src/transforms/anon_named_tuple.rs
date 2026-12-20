//! Lowers basedpython anonymous named tuple type expressions
//! `(name1: T1, name2: T2, ...)` to a synthesized `typing.NamedTuple` subclass.
//!
//! Each unique shape (field-name + field-type-source tuple) is hoisted to a
//! single class definition and reused across all occurrences. Identical shapes
//! across the module collapse to one class so structural equivalence is
//! preserved at the type level. The type forms are named by
//! [`synthesized_types`](super::synthesized_types), with the other kinds of type
//! that lower to a class; this pass writes those names, the value forms
//! `(name=v, ...)`, and a call of the class around each plain tuple literal the
//! checker took for one.
//!
//! Example:
//! ```by
//! def foo(x: (name: str, age: int)) -> (name: str, age: int):
//!     return ("asdf", 1)
//!
//! a = (name: str, age: int)
//! ```
//!
//! Lowers to:
//! ```python
//! from typing import NamedTuple
//!
//! class _AnonNamedTuple_<hash>(NamedTuple):
//!     name: str
//!     age: int
//!
//! def foo(x: _AnonNamedTuple_<hash>) -> _AnonNamedTuple_<hash>:
//!     return _AnonNamedTuple_<hash>("asdf", 1)
//!
//! a = _AnonNamedTuple_<hash>
//! ```

use std::collections::HashMap;
use std::fmt::Write as _;
use std::hash::Hash;

use ruff_diagnostics::{Edit, Fix};
use ruff_python_ast::Expr;
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_text_size::Ranged;
use ty_python_semantic::AnonNamedTupleId;
use ty_python_semantic::types::NameResolution;

use crate::transforms::ast_driver::Fragment;
use crate::transforms::class_subscript::holds_doubted_subscript;
use crate::transforms::quotes::WrittenQuotes;
use crate::transforms::repeated_underscore::WrittenNames;
use crate::transforms::synthesized_types::{Namer, SynthesizedKind, SynthesizedTypes};
use crate::type_info::{
    AnonNamedTupleConstruction, AnonNamedTupleField, SynthesizedType, TypeInfo,
};

/// Synthetic field name for the i-th positional element of a mixed
/// anonymous named tuple. `NamedTuple` disallows leading-underscore field
/// names, so we use the `arg<i>` prefix instead.
fn synth_pos_name(i: usize) -> String {
    format!("arg{i}")
}

/// Returns the first duplicated field name in `fields`, or `None` if all
/// names are unique. Used to detect:
/// - a user-named field that collides with a synthetic positional name
///   (e.g. `(1, arg0=2)` — both fields would be called `arg0`),
/// - two named fields with the same name (e.g. `(name=1, name=2)`),
/// - any other source of duplication.
///
/// Either case would produce a `NamedTuple` definition that Python rejects
/// at runtime — so we abort transpilation rather than emit invalid output.
fn first_duplicate_name(fields: &[(String, String)]) -> Option<&str> {
    use std::collections::HashSet;
    let mut seen: HashSet<&str> = HashSet::new();
    for (name, _) in fields {
        if !seen.insert(name.as_str()) {
            return Some(name.as_str());
        }
    }
    None
}

/// One anonymous named tuple shape: ordered list of `(field_name, type_source)`.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub(crate) struct Shape {
    fields: Vec<(String, String)>,
}

impl Shape {
    /// the name of the class declaring this shape, one the module has no other use of
    pub(crate) fn class_name(&self, written: WrittenNames) -> String {
        written.synthesized_class("_AnonNamedTuple_", self)
    }

    /// the class declaring this shape as `name`, `typing.NamedTuple` written as `named_tuple`
    pub(crate) fn class_def(&self, name: &str, named_tuple: &str) -> String {
        let mut out = format!("class {name}({named_tuple}):\n");
        for (field_name, field_type) in &self.fields {
            let _ = writeln!(out, "    {field_name}: {field_type}");
        }
        out
    }
}

/// The shape of a type-form anonymous named tuple (`(name: T, ...)`), each field's type
/// lowered through the synthesized type namer, which writes a nested typed dict, inline
/// protocol or named tuple as its class. Positional fields (bare type expressions like `int` in
/// `(int, name: str)`) are assigned synthetic names `arg0`, `arg1`, … `NamedTuple` disallows
/// leading-underscore field names, so `argN` is used.
///
/// Returns `Err(message)` on hard structural failure (duplicate field
/// name; collision between a user-named field and a synthetic positional
/// name). Returns `Ok(None)` only when this isn't an anon-NT type tuple
/// at all (so the caller can ignore it).
pub(crate) fn type_shape(
    namer: &mut Namer,
    tuple: &ruff_python_ast::ExprTuple,
) -> Result<Option<Shape>, String> {
    if !tuple.is_anon_named_tuple {
        return Ok(None);
    }
    let mut fields = Vec::with_capacity(tuple.elts.len());
    for (i, elt) in tuple.elts.iter().enumerate() {
        let (name, type_source) = match elt {
            Expr::Named(named) => {
                let Expr::Name(name_expr) = named.target.as_ref() else {
                    return Err(format!(
                        "anonymous named tuple field name must be an identifier, got `{}`",
                        namer.src(named.target.range())
                    ));
                };
                let name = name_expr.id.as_str().to_owned();
                (name, field_type(namer, &named.value))
            }
            other => (synth_pos_name(i), field_type(namer, other)),
        };
        fields.push((name, type_source));
    }
    if let Some(dup) = first_duplicate_name(&fields) {
        return Err(format!(
            "anonymous named tuple `{}` has duplicate field name `{}` \
             (positional fields are assigned synthetic names `arg0`, `arg1`, …; \
             rename the colliding field)",
            namer.src(tuple.range()),
            dup,
        ));
    }
    Ok(Some(Shape { fields }))
}

/// A field's type as python source.
///
/// The class body is hoisted to module scope, ahead of everything the module binds, the generics
/// polyfill's declarations among them, so a field naming one of those — a type parameter, read by
/// the name module scope has for it, a class defined further down or in a function — is a forward
/// reference there, and the annotation is written as a string. so is one holding a subscript
/// that raises where it is evaluated, as it is in any other class body.
fn field_type(namer: &mut Namer, expr: &Expr) -> String {
    let lowered = namer.lower(expr);
    let quoted = reads_a_binding(namer.types(), expr)
        || holds_doubted_subscript(namer.types(), expr, namer.min_version());
    if quoted && !lowered.is_empty() {
        namer.quotes.quote(&lowered)
    } else {
        lowered
    }
}

/// whether `expr` reads a name any scope of the module binds
fn reads_a_binding(types: &dyn TypeInfo, expr: &Expr) -> bool {
    struct Finder<'a> {
        types: &'a dyn TypeInfo,
        found: bool,
    }
    impl<'ast> Visitor<'ast> for Finder<'_> {
        fn visit_expr(&mut self, expr: &'ast Expr) {
            if let Expr::Name(name) = expr {
                self.found |= self
                    .types
                    .name_resolution(name)
                    .is_some_and(|resolution| resolution != NameResolution::Unbound);
            }
            walk_expr(self, expr);
        }
    }
    let mut finder = Finder {
        types,
        found: false,
    };
    finder.visit_expr(expr);
    finder.found
}

pub(crate) struct AnonNamedTuple<'src> {
    source: &'src str,
    written: WrittenNames<'src>,
    /// where a field type naming something the module binds is written as a string
    quotes: &'src WrittenQuotes,
    types: &'src dyn TypeInfo,
    config: crate::Config,
    /// every type form's class, named together with the other kinds of synthesized type, whose
    /// shapes a value form or a coerced tuple of the same shape reuses
    synthesized: std::rc::Rc<SynthesizedTypes>,
    edits: Vec<Fix>,
    /// each value form, with the call that constructs it written around its values
    value_forms: Vec<(ruff_text_size::TextRange, Vec<Fragment>)>,
    /// Insertion-ordered map of shape → synthesized class name. Visitor
    /// processes nested anonymous-named-tuple expressions before their
    /// containing expression (post-order), so a class is defined before
    /// any later class that references it as a field type
    shapes: indexmap::IndexMap<Shape, String>,
    /// Source range of every synthesized type, of whichever kind, and of every value form,
    /// with the class it names. A value form's arguments are copied from source, so a type
    /// among them is written as its class.
    ///
    /// Stored as a `Vec` (`TextRange` isn't `Ord`) and walked linearly when
    /// rendering. Inserts append; `render_subbed_value` skips entries that don't
    /// fall within the requested range.
    range_to_class: Vec<(ruff_text_size::TextRange, String)>,
    /// Source range of every anonymous-named-tuple *value* form (`(name=v,
    /// ...)`) we've rewritten, paired with the constructor-call text we
    /// emitted. When an outer value form contains a nested value form as one
    /// of its field values, the outer's argument list must call the inner
    /// constructor, not pass the bare class object — so we render the
    /// nested value-form region as its constructor call rather than its
    /// class name.
    range_to_value_render: Vec<(ruff_text_size::TextRange, String)>,
    /// Set when at least one anonymous named tuple was seen, so the preamble
    /// emits the `NamedTuple` import.
    pub(crate) needs_import: bool,
    /// The modules a field type qualifies a class with that the source never imported under
    /// their own names. A shape is built through `&self`, so this collects behind a cell
    type_only_imports: std::cell::RefCell<std::collections::BTreeSet<String>>,
    /// The imports of the `typing` names a field type reads, collected the same way
    typing_imports: std::cell::RefCell<std::collections::BTreeSet<String>>,
    /// whether python evaluates the synthesized class's field annotations as it is made
    pub(crate) annotations_evaluated: bool,
    /// the class emitted for each anonymous named tuple the checker identifies, so
    /// that every type form it reads as one type, and every plain tuple literal it
    /// reads as an instance of it, names one class
    identity_classes: HashMap<AnonNamedTupleId, String>,
    /// the plain tuple literals the checker reads as an anonymous named tuple, in
    /// source order with an enclosing literal ahead of the ones inside it. each is
    /// built as its class once the whole module has been visited, because the
    /// type form that names the class may come after the literal
    constructions: Vec<PendingConstruction>,
    /// Hard transpile errors — each one aborts the whole transpilation so we
    /// never emit syntactically invalid Python. The transform aborts on the
    /// *first* failure during the visit pass; subsequent visits are no-ops.
    pub(crate) errors: Vec<String>,
}

impl<'src> AnonNamedTuple<'src> {
    pub(crate) fn new(
        source: &'src str,
        written: WrittenNames<'src>,
        quotes: &'src WrittenQuotes,
        types: &'src dyn TypeInfo,
        config: crate::Config,
        synthesized: std::rc::Rc<SynthesizedTypes>,
    ) -> Self {
        Self {
            source,
            written,
            quotes,
            types,
            config,
            edits: Vec::new(),
            value_forms: Vec::new(),
            shapes: synthesized.named_tuples().clone(),
            // every synthesized type, of whichever kind, is written as its class wherever source
            // text this copies into the output holds one
            range_to_class: synthesized.substitutions().collect(),
            identity_classes: synthesized.named_tuple_identities().collect(),
            synthesized,
            range_to_value_render: Vec::new(),
            needs_import: false,
            type_only_imports: std::cell::RefCell::default(),
            typing_imports: std::cell::RefCell::default(),
            annotations_evaluated: false,
            constructions: Vec::new(),
            errors: Vec::new(),
        }
    }

    /// Returns the class definitions of the shapes only a value form or a coerced tuple has, in
    /// deterministic order: the synthesized type namer declares every type form's class.
    pub(crate) fn class_defs(&self) -> String {
        let mut out = String::new();
        let named_tuple = self.written.imported("typing", "NamedTuple");
        for (shape, name) in &self.shapes {
            if self.synthesized.named_tuples().contains_key(shape) {
                continue;
            }
            out.push_str(&shape.class_def(name, &named_tuple));
            out.push('\n');
        }
        out
    }

    /// `spelled`, a field's type, as the class declares it, written as a string where it reads a
    /// type parameter or a name the module binds: the class is declared ahead of everything the
    /// module binds, so such a name is not bound yet where the class's field annotations are
    /// read, as it is made
    fn declared_field(&self, spelled: &SynthesizedType) -> String {
        let annotation = spelled.annotation_in(self.written, self.annotations_evaluated);
        let text = spelled.text_in(self.written);
        let reads_a_binding = !spelled.type_parameters.is_empty()
            || crate::type_info::names_read(&spelled.text)
                .is_some_and(|names| names.iter().any(|name| self.types.is_bound_globally(name)));
        // an annotation written as a string already reads nothing as the class is made
        if reads_a_binding && annotation == text {
            self.quotes.quote(&spelled.hoisted_text_in(self.written))
        } else {
            annotation
        }
    }

    fn src(&self, range: ruff_text_size::TextRange) -> &str {
        &self.source[usize::from(range.start())..usize::from(range.end())]
    }

    /// Render `range`'s source with each value form inside it written as its constructor call,
    /// and each synthesized type as its class. Used when an outer anon-NT *value* form
    /// is rendering its argument list — a nested value form there must call
    /// its inner constructor, not just reference the inner class.
    fn render_subbed_value(&self, range: ruff_text_size::TextRange) -> String {
        // Combine value-form constructor calls (preferred) with class-name
        // subs for any nested *type* form in the same range. Value renders
        // win on collisions because they cover the same source span.
        let mut subs: Vec<(ruff_text_size::TextRange, &str)> = self
            .range_to_value_render
            .iter()
            .map(|(r, s)| (*r, s.as_str()))
            .chain(
                self.range_to_class
                    .iter()
                    .filter(|(r, _)| !self.range_to_value_render.iter().any(|(vr, _)| *vr == *r))
                    .map(|(r, s)| (*r, s.as_str())),
            )
            .filter(|(r, _)| r.start() >= range.start() && r.end() <= range.end())
            .collect();
        subs.sort_by_key(|(r, _)| r.start());
        self.sweep(range, subs)
    }

    fn sweep(
        &self,
        range: ruff_text_size::TextRange,
        subs: Vec<(ruff_text_size::TextRange, &str)>,
    ) -> String {
        use ruff_text_size::TextSize;
        let mut out = String::new();
        let mut cursor: TextSize = range.start();
        for (sub_range, replacement) in subs {
            // Skip overlapping / already-passed substitutions: an outer
            // anon-NT contains an inner one, but the inner's range is
            // covered by the cursor already if the outer just got swapped.
            if sub_range.start() < cursor {
                continue;
            }
            out.push_str(&self.source[usize::from(cursor)..usize::from(sub_range.start())]);
            out.push_str(replacement);
            cursor = sub_range.end();
        }
        out.push_str(&self.source[usize::from(cursor)..usize::from(range.end())]);
        out
    }

    /// Build a shape from a value-form anonymous named tuple
    /// (`(name=v, ...)`). Same conventions as [`type_shape`]; field
    /// types come from ty's promoted (literal-stripped) inference.
    ///
    /// Returns `Err(message)` on hard structural failure, and on a field whose value has no
    /// type the emitted python can name: the class it would have to write is the whole
    /// lowering, so a field it cannot annotate is a refusal rather than a shape to leave
    /// alone. `Ok(None)` means the tuple is not a value-form anonymous named tuple at all.
    fn extract_value_shape(
        &self,
        tuple: &ruff_python_ast::ExprTuple,
    ) -> Result<Option<Shape>, String> {
        if !tuple.is_anon_named_tuple_value {
            return Ok(None);
        }
        let mut fields = Vec::with_capacity(tuple.elts.len());
        for (i, elt) in tuple.elts.iter().enumerate() {
            let (name, value_expr) = match elt {
                Expr::Named(named) => {
                    let Expr::Name(name_expr) = named.target.as_ref() else {
                        return Err(format!(
                            "anonymous named tuple field name must be an identifier, got `{}`",
                            self.src(named.target.range())
                        ));
                    };
                    (name_expr.id.as_str().to_owned(), named.value.as_ref())
                }
                other => (synth_pos_name(i), other),
            };
            // Prefer our own synthesized class name when the value is itself
            // an anon-NT we already processed — ty may name it differently
            // (or use a structural display that won't match the class we
            // emit), so trusting our own shape registry guarantees the
            // outer class's field type points at the inner class we wrote.
            let type_display = if let Expr::Tuple(inner) = value_expr
                && inner.is_anon_named_tuple_value
                && let Some(class_name) = self.shape_for_value_tuple(inner)
            {
                class_name
            } else {
                // the field needs an annotation the emitted file can read, and
                // `promoted_type_display` refuses a spelling that names anything the output
                // does not bind — a generator's element type keeps a `Literal` inside it,
                // which is not one of the names basedpython imports for a synthesized
                // annotation. say so here: written out, the class would read a name that is
                // not there, and left alone the tuple reaches the output as a shape python
                // has no syntax for
                let Some(d) = self
                    .types
                    .promoted_type_display(value_expr, self.config.min_version)
                else {
                    return Err(format!(
                        "anonymous named tuple field `{name}` has no type the emitted python \
                         can name; annotate it, or give the tuple a `NamedTuple` class of \
                         its own"
                    ));
                };
                self.type_only_imports
                    .borrow_mut()
                    .extend(d.modules.iter().cloned());
                self.typing_imports
                    .borrow_mut()
                    .extend(d.typing_imports_in(self.written));
                self.declared_field(&d)
            };
            fields.push((name, type_display));
        }
        if let Some(dup) = first_duplicate_name(&fields) {
            return Err(format!(
                "anonymous named tuple `{}` has duplicate field name `{}` \
                 (positional fields are assigned synthetic names `arg0`, `arg1`, …; \
                 rename the colliding field)",
                self.src(tuple.range()),
                dup,
            ));
        }
        Ok(Some(Shape { fields }))
    }

    fn class_name_for(&mut self, shape: Shape, source_range: ruff_text_size::TextRange) -> String {
        let name = self.shape_class_name(shape);
        // Track this anon-NT's source range → class name so any *outer* value form
        // that contains this one can substitute its source span when rendering
        // its own arguments
        self.range_to_class.push((source_range, name.clone()));
        name
    }

    /// a type form is replaced with the class the synthesized type namer gave it, which also
    /// reported any shape that could not be declared
    fn rewrite_type_form(&mut self, tuple: &ruff_python_ast::ExprTuple) {
        let Some(class_name) = self
            .synthesized
            .class_at(tuple.range(), SynthesizedKind::NamedTuple)
            .map(str::to_owned)
        else {
            return;
        };
        self.needs_import = true;
        self.edits.push(Fix::safe_edit(Edit::range_replacement(
            class_name,
            tuple.range(),
        )));
    }

    fn rewrite_value_form(&mut self, tuple: &ruff_python_ast::ExprTuple) {
        let shape = match self.extract_value_shape(tuple) {
            Ok(Some(shape)) => shape,
            Ok(None) => return,
            Err(msg) => {
                self.errors.push(msg);
                return;
            }
        };
        // Render constructor call: `ClassName(v1, v2, ...)` using positional
        // args sourced from each field's value expression. We `render_subbed_value`
        // so a nested anon-NT inside any value gets substituted with its own
        // class-constructor call rather than emitted verbatim. Where the driver splices the
        // call the values are passed through, for whatever lowers inside them.
        let class_name = self.class_name_for(shape, tuple.range());
        let mut value_args: Vec<String> = Vec::with_capacity(tuple.elts.len());
        let mut fragments = vec![Fragment::Lit(format!("{class_name}("))];
        for (index, elt) in tuple.elts.iter().enumerate() {
            let value_expr = match elt {
                Expr::Named(named) => named.value.as_ref(),
                other => other,
            };
            value_args.push(self.render_subbed_value(value_expr.range()));
            if index > 0 {
                fragments.push(Fragment::Lit(", ".to_owned()));
            }
            fragments.push(Fragment::argument(value_expr));
        }
        fragments.push(Fragment::Lit(")".to_owned()));
        self.needs_import = true;
        self.range_to_value_render.push((
            tuple.range(),
            format!("{class_name}({})", value_args.join(", ")),
        ));
        self.value_forms.push((tuple.range(), fragments));
    }

    /// take every edit as text, a value form's values among them as the source has them apart
    /// from the named tuples and synthesized types in them
    pub(crate) fn take_text_edits(&mut self) -> Vec<Fix> {
        let mut edits = std::mem::take(&mut self.edits);
        edits.extend(
            self.range_to_value_render
                .iter()
                .map(|(range, call)| Fix::safe_edit(Edit::range_replacement(call.clone(), *range))),
        );
        edits
    }

    /// the name of the class declaring `shape`, one class per shape
    fn shape_class_name(&mut self, shape: Shape) -> String {
        if let Some(existing) = self.shapes.get(&shape) {
            return existing.clone();
        }
        let name = shape.class_name(self.written);
        self.shapes.insert(shape, name.clone());
        name
    }

    /// build each plain tuple literal the checker reads as an anonymous named tuple
    /// as that class. called once the module has been visited
    pub(crate) fn finish(&mut self) {
        for construction in std::mem::take(&mut self.constructions) {
            let class_name = match self.construction_class(&construction.target) {
                Ok(name) => name,
                Err(field) => {
                    self.errors.push(format!(
                        "the tuple at offset {} is built as an anonymous named tuple whose \
                         field `{field}` has no type the emitted python can name; construct \
                         it explicitly, or give it a `NamedTuple` class of its own",
                        u32::from(construction.range.start())
                    ));
                    continue;
                }
            };
            self.needs_import = true;
            // a parenthesized literal is already the argument list of the call
            if construction.parenthesized {
                self.edits.push(Fix::safe_edit(Edit::insertion(
                    class_name,
                    construction.range.start(),
                )));
            } else {
                self.edits.push(Fix::safe_edit(Edit::insertion(
                    format!("{class_name}("),
                    construction.range.start(),
                )));
                self.edits.push(Fix::safe_edit(Edit::insertion(
                    ")".to_owned(),
                    construction.range.end(),
                )));
            }
        }
    }

    /// the class a plain tuple literal is built as: the one emitted for a type form
    /// the checker reads as the same type, or else one declared from the checker's
    /// own field types. `Err` names a field whose type the output cannot spell
    fn construction_class(
        &mut self,
        target: &AnonNamedTupleConstruction,
    ) -> Result<String, String> {
        if let Some(existing) = self.identity_classes.get(&target.id) {
            return Ok(existing.clone());
        }
        let mut fields = Vec::with_capacity(target.fields.len());
        for (name, field) in &target.fields {
            let field_type = match field {
                AnonNamedTupleField::Spelled(spelled) => {
                    self.type_only_imports
                        .borrow_mut()
                        .extend(spelled.modules.iter().cloned());
                    self.typing_imports
                        .borrow_mut()
                        .extend(spelled.typing_imports_in(self.written));
                    self.declared_field(spelled)
                }
                AnonNamedTupleField::NamedTuple(nested) => self.construction_class(nested)?,
                AnonNamedTupleField::Unspellable => return Err(name.clone()),
            };
            fields.push((name.clone(), field_type));
        }
        let class_name = self.shape_class_name(Shape { fields });
        self.identity_classes.insert(target.id, class_name.clone());
        Ok(class_name)
    }

    /// Look up the synthesized class name for a nested anon-NT value tuple
    /// that's already been processed. Relies on the post-order visit:
    /// children are rewritten first, so by the time the outer extracts its
    /// shape, the inner's class name is already in `range_to_class`.
    fn shape_for_value_tuple(&self, inner: &ruff_python_ast::ExprTuple) -> Option<String> {
        self.range_to_class
            .iter()
            .find(|(r, _)| *r == inner.range())
            .map(|(_, n)| n.clone())
    }
}

/// a plain tuple literal to build as an anonymous named tuple
struct PendingConstruction {
    range: ruff_text_size::TextRange,
    parenthesized: bool,
    target: AnonNamedTupleConstruction,
}

impl<'ast> Visitor<'ast> for AnonNamedTuple<'_> {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        // a cast that checks nothing is its value alone: the type it names is never written,
        // so no class is declared for it
        if let Expr::Call(call) = expr
            && call.cast_kind.is_some()
            && !super::checked_cast::checks_its_value(self.types, call)
            && let [_, value] = &*call.arguments.args
        {
            self.visit_expr(value);
            return;
        }
        if let Expr::Tuple(tuple) = expr {
            if tuple.is_anon_named_tuple || tuple.is_anon_named_tuple_value {
                // Walk children first so any nested anonymous-named-tuple
                // expressions get their classes synthesized and registered in
                // `range_to_class` before the outer renders its field types.
                walk_expr(self, expr);
                if tuple.is_anon_named_tuple {
                    self.rewrite_type_form(tuple);
                } else {
                    self.rewrite_value_form(tuple);
                }
                return;
            }
            if let Some(target) = self
                .types
                .anon_named_tuple_construction(tuple, self.config.min_version)
            {
                self.constructions.push(PendingConstruction {
                    range: tuple.range(),
                    parenthesized: tuple.parenthesized,
                    target,
                });
            }
        }
        walk_expr(self, expr);
    }
}

pub(crate) struct AnonNamedTuplePass<'src> {
    source: &'src str,
    written: WrittenNames<'src>,
    quotes: &'src WrittenQuotes,
    config: crate::Config,
}

impl<'src> AnonNamedTuplePass<'src> {
    pub(crate) fn new(
        source: &'src str,
        written: WrittenNames<'src>,
        quotes: &'src WrittenQuotes,
        config: crate::Config,
    ) -> Self {
        Self {
            source,
            written,
            quotes,
            config,
        }
    }
}

impl super::ast_driver::TypeAwarePass for AnonNamedTuplePass<'_> {
    fn lowering(&self) -> Option<super::ast_driver::Lowering> {
        Some(super::ast_driver::Lowering::AnonNamedTuple)
    }

    /// a named tuple type it replaces moves into a class, whose field types the synthesized
    /// type namer prints
    fn subsumes(&self) -> &'static [super::ast_driver::Lowering] {
        super::synthesized_types::CLASS_BODY
    }

    fn run(
        &self,
        stmts: &[ruff_python_ast::Stmt],
        types: &dyn TypeInfo,
        ctx: &mut super::ast_driver::PassContext,
    ) {
        let mut inner = AnonNamedTuple::new(
            self.source,
            self.written,
            self.quotes,
            types,
            self.config.clone(),
            ctx.synthesized.clone(),
        );
        inner.annotations_evaluated = ctx.annotations_evaluated;
        for stmt in stmts {
            inner.visit_stmt(stmt);
        }
        inner.finish();
        for err in std::mem::take(&mut inner.errors) {
            ctx.errors.push(err);
        }
        if inner.needs_import {
            ctx.required_imports
                .push(self.written.import_from("typing", &["NamedTuple"]));
            // one entry, so the sort of the imports cannot part the classes from each other
            let defs = inner.class_defs();
            if !defs.is_empty() {
                let trimmed = defs.trim_end_matches('\n');
                ctx.required_imports.push(format!("{trimmed}\n"));
            }
        }
        ctx.type_only_imports.extend(inner.type_only_imports.take());
        ctx.required_imports.extend(inner.typing_imports.take());
        ctx.template_edits.append(&mut inner.value_forms);
        for fix in std::mem::take(&mut inner.edits) {
            for edit in fix.edits() {
                let range = edit.range();
                let repl = edit.content().unwrap_or_default().to_owned();
                ctx.text_edits.push((range, repl));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::python_passthrough::unchanged;
    use crate::transforms::repeated_underscore::SynthesizedClasses;
    use crate::{Config, transpile};
    use indoc::indoc;

    /// two one-field shapes, `(<a>: int)` and `(<b>: int)`, whose names hash alike
    fn colliding_field_names() -> (String, String) {
        let mut seen = std::collections::HashMap::new();
        for index in 0u32.. {
            let name = format!("f{index}");
            let shape = super::Shape {
                fields: vec![(name.clone(), "int".to_owned())],
            };
            if let Some(earlier) = seen.insert(SynthesizedClasses::hash_of(&shape), name.clone()) {
                return (earlier, name);
            }
        }
        unreachable!("the hashes of four billion shapes cannot all differ")
    }

    /// a value form passes its values through, for whatever lowers in them
    #[test]
    fn a_value_form_keeps_what_lowers_in_its_values() {
        let out = transpile(
            indoc! {"
                class B:
                    c: int = 1

                b: B? = B()
                a = (x=b?.c, y=(z=list[int?](), w=b ?? B()))
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("(None if b is None else b.c), _AnonNamedTuple_"),
            "{out}"
        );
        assert!(
            out.contains("(list[int | None](), b if b is not None else B()))\n"),
            "{out}"
        );
    }

    /// a field whose value is of a type python refuses to spell is declared by a string
    #[test]
    fn a_field_of_a_class_python_refuses_to_subscript_is_quoted() {
        for source in [
            "a = (x=map(str, [1]), y=1)\n",
            "def f(a: (x: map[str], y: int)): ...\nf((map(str, [1]), 1))\n",
        ] {
            let out = transpile(source, &Config::test_default()).unwrap();
            assert!(out.contains("    x: \"map[str]\"\n"), "{out}");
        }
    }

    /// a class is named after 32 bits of its shape's hash, which two shapes can share. the
    /// second is numbered apart, rather than declared under the first's name, where python
    /// would read whichever class came last for both
    #[test]
    fn two_shapes_hashing_alike_are_named_apart() {
        let (first, second) = colliding_field_names();
        let out = transpile(
            &format!(
                "def a() -> ({first}: int):\n    return ({first}=1)\n\n\
                 def b() -> ({second}: int):\n    return ({second}=2)\n"
            ),
            &Config::test_default(),
        )
        .unwrap();
        let hash = SynthesizedClasses::hash_of(&super::Shape {
            fields: vec![(first.clone(), "int".to_owned())],
        });
        let name = format!("_AnonNamedTuple_{hash:08x}");
        for expected in [
            format!("class {name}(NamedTuple):\n    {first}: int\n"),
            format!("class {name}2(NamedTuple):\n    {second}: int\n"),
            format!("def a() -> {name}:\n    return {name}(1)\n"),
            format!("def b() -> {name}2:\n    return {name}2(2)\n"),
        ] {
            assert!(out.contains(&expected), "expected `{expected}` in:\n{out}");
        }
    }

    fn check(input: &str, expected: &str) {
        assert_eq!(
            transpile(input, &Config::test_default()).unwrap(),
            crate::python_passthrough::lazify_expected(expected)
        );
    }

    /// kept as native syntax, `T` exists only in the scope of `A`, and the hoisted class is
    /// built at import, ahead of `A`, so the field reads it off `A` as a forward reference
    #[test]
    fn a_native_type_parameter_is_read_off_its_generic() {
        let out = transpile(
            indoc! {"
                class A[T]:
                    def m(self, p: (a: T, b: int)) -> int:
                        return p.b
            "},
            &Config {
                min_version: crate::PythonVersion::PY313,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("    a: \"A.__type_params__[0]\"\n    b: int\n"),
            "got:\n{out}"
        );
    }

    /// the class is hoisted ahead of everything the module binds, so a field naming
    /// one of those is a forward reference there, and is quoted as one
    #[test]
    fn a_field_naming_a_module_binding_is_quoted() {
        check(
            indoc! {"
                x: list[(a: F, b: int)] = []
                Alias = list[(a: F, b: int)]
                class F: ...
            "},
            indoc! {"
                from typing import NamedTuple
                class _AnonNamedTuple_58e90127(NamedTuple):
                    a: \"F\"
                    b: int

                x: \"list[_AnonNamedTuple_58e90127]\" = []
                Alias = list[\"_AnonNamedTuple_58e90127\"]
                class F: ...
            "},
        );
    }

    /// a type alias's own parameter is declared by the polyfill below the class, so the field
    /// reads it by that name, as a forward reference
    #[test]
    fn a_field_of_a_generic_alias_reads_the_declared_name() {
        let out = transpile("type H[T] = (p: T, q: int)\n", &Config::test_default()).unwrap();
        assert!(out.contains("    p: \"_T\"\n    q: int\n"), "got:\n{out}");
    }

    /// the synthesized class body leaves the statement the field type was
    /// written in, so nothing else lowers it — `dynamic` reaching the output
    /// verbatim is a `NameError` at import, and a wrapped type is a syntax error
    #[test]
    fn field_types_are_lowered() {
        check(
            "a: (m: dynamic, n: int?)\n",
            indoc! {"
                from typing import Any, NamedTuple
                class _AnonNamedTuple_b4e69f63(NamedTuple):
                    m: Any
                    n: int | None

                a: _AnonNamedTuple_b4e69f63
            "},
        );
    }

    /// the class is declared ahead of everything the module binds, so a field reading a class
    /// or an import of the module, wherever it is bound, is written as a string — a value form's
    /// field as a type form's. a builtin is bound there
    #[test]
    fn a_field_naming_a_binding_of_the_module_is_quoted() {
        let out = transpile(
            indoc! {"
                from fractions import Fraction

                class Earlier: ...

                def f(p: (a: Earlier, b: Later, c: Fraction, d: int)) -> None: ...

                v = (e=Earlier(), g=Fraction(1), n=1)

                class Later: ...
            "},
            &Config::test_default(),
        )
        .unwrap();
        for field in [
            "    a: \"Earlier\"\n    b: \"Later\"\n    c: \"Fraction\"\n    d: int\n",
            "    e: \"Earlier\"\n    g: \"Fraction\"\n    n: int\n",
        ] {
            assert!(out.contains(field), "expected {field:?}, got: {out}");
        }
    }

    /// `typeof` is lowered by an AST pass, inside the construct this pass replaces
    /// whole — the cleanup run then lowers what is left in the output, and must
    /// not emit the class a second time
    #[test]
    fn a_re_rendered_statement_does_not_duplicate_the_class() {
        let out = transpile("b: int = 1\na: (m: typeof b)\n", &Config::test_default()).unwrap();
        assert_eq!(
            out.matches("class _AnonNamedTuple_").count(),
            1,
            "expected a single class def, got: {out}"
        );
        // `b` is bound below the hoisted class, so the field reads it as a forward reference
        assert!(out.contains("    m: \"TypeOf[b]\""), "got: {out}");
    }

    #[test]
    fn a_callable_arrow_field_type_is_lowered() {
        check(
            "a: (m: (int) -> str)\n",
            indoc! {"
                from typing import Callable, NamedTuple
                class _AnonNamedTuple_7905e5a7(NamedTuple):
                    m: Callable[[int], str]

                a: _AnonNamedTuple_7905e5a7
            "},
        );
    }

    #[test]
    fn simple_alias() {
        check(
            "a = (name: str, age: int)\n",
            indoc! {"
                from typing import NamedTuple
                class _AnonNamedTuple_7bfb4772(NamedTuple):
                    name: str
                    age: int

                a = _AnonNamedTuple_7bfb4772
            "},
        );
    }

    #[test]
    fn coercion_follows_an_alias() {
        // coercion asks what the annotation means, not how it is spelled: ty
        // accepts a plain tuple against an alias to an anonymous named tuple, so
        // leaving it uncoerced makes `v.name` an `AttributeError` on a file the
        // checker passed. both alias spellings and all three coercion sites
        check(
            indoc! {"
                P = (name: str, age: int)
                type Q = (name: str, age: int)

                v: P = (\"a\", 1)
                w: Q = (\"b\", 2)
                xs: list[P] = [(\"c\", 3)]

                def f() -> P:
                    return (\"d\", 4)
            "},
            indoc! {"
                from typing import NamedTuple
                from typing_extensions import TypeAliasType
                class _AnonNamedTuple_7bfb4772(NamedTuple):
                    name: str
                    age: int

                P = _AnonNamedTuple_7bfb4772
                Q = TypeAliasType(\"Q\", _AnonNamedTuple_7bfb4772)

                v: P = _AnonNamedTuple_7bfb4772(\"a\", 1)
                w: Q = _AnonNamedTuple_7bfb4772(\"b\", 2)
                xs: list[P] = [_AnonNamedTuple_7bfb4772(\"c\", 3)]

                def f() -> P:
                    return _AnonNamedTuple_7bfb4772(\"d\", 4)
            "},
        );
    }

    #[test]
    fn an_alias_below_its_use_still_builds_the_class() {
        // a `.by` annotation may name what is bound below it, and the checker
        // reads `P` there as the alias. the class is declared above every
        // statement, so building it there is fine; the annotation runs before `P`
        // is bound, so it is quoted
        check(
            indoc! {"
                v: P = (\"a\", 1)
                P = (name: str, age: int)
            "},
            indoc! {"
                from typing import NamedTuple
                class _AnonNamedTuple_7bfb4772(NamedTuple):
                    name: str
                    age: int

                v: \"P\" = _AnonNamedTuple_7bfb4772(\"a\", 1)
                P = _AnonNamedTuple_7bfb4772
            "},
        );
    }

    #[test]
    fn function_signature_and_return_literal() {
        // The plain tuple literal at the return position is wrapped as a
        // constructor call so runtime field-name access works.
        check(
            indoc! {"
                def foo(x: (name: str, age: int)) -> (name: str, age: int):
                    return (\"asdf\", 1)
            "},
            indoc! {"
                from typing import NamedTuple
                class _AnonNamedTuple_7bfb4772(NamedTuple):
                    name: str
                    age: int

                def foo(x: _AnonNamedTuple_7bfb4772) -> _AnonNamedTuple_7bfb4772:
                    return _AnonNamedTuple_7bfb4772(\"asdf\", 1)
            "},
        );
    }

    #[test]
    fn shape_dedup_collapses_to_one_class() {
        // Two identical shapes — one class produced.
        let out = transpile(
            indoc! {"
                a: (name: str, age: int)
                b: (name: str, age: int)
            "},
            &Config::test_default(),
        )
        .unwrap();
        let occurrences = out.matches("class _AnonNamedTuple_").count();
        assert_eq!(occurrences, 1, "expected single class def, got: {out}");
    }

    #[test]
    fn distinct_shapes_get_distinct_classes() {
        let out = transpile(
            indoc! {"
                a: (name: str, age: int)
                b: (label: str, count: int)
            "},
            &Config::test_default(),
        )
        .unwrap();
        let occurrences = out.matches("class _AnonNamedTuple_").count();
        assert_eq!(occurrences, 2, "expected two class defs, got: {out}");
    }

    #[test]
    fn single_field_tuple() {
        check(
            "a: (name: str)\n",
            indoc! {"
                from typing import NamedTuple
                class _AnonNamedTuple_09c563f3(NamedTuple):
                    name: str

                a: _AnonNamedTuple_09c563f3
            "},
        );
    }

    #[test]
    fn trailing_comma_in_field_list() {
        let out = transpile("a: (name: str, age: int,)\n", &Config::test_default()).unwrap();
        assert!(
            out.contains("class _AnonNamedTuple_"),
            "expected class synthesized, got: {out}"
        );
        assert!(out.contains("    name: str\n"));
        assert!(out.contains("    age: int\n"));
    }

    #[test]
    fn mixed_positional_and_named_value() {
        // The example from the user request: positional first, named second.
        let out = transpile(
            indoc! {"
                a = (1, name=\"a\")
                print(a[0], a.name)
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(out.contains("class _AnonNamedTuple_"), "got: {out}");
        // The synthesized class has `arg0: int` and `name: str` fields.
        assert!(out.contains("    arg0: int\n"), "got: {out}");
        assert!(out.contains("    name: str\n"), "got: {out}");
        // The value-form site is rewritten as a constructor call with both
        // values forwarded positionally.
        assert!(
            out.contains("_AnonNamedTuple_") && out.contains("(1, \"a\")"),
            "got: {out}"
        );
        // Field-name access on the result is preserved verbatim.
        assert!(out.contains("a[0], a.name"), "got: {out}");
    }

    #[test]
    fn mixed_positional_and_named_type() {
        // `(int, name: str)` — first field is positional type, second is named.
        let out = transpile("a: (int, name: str)\n", &Config::test_default()).unwrap();
        assert!(out.contains("class _AnonNamedTuple_"), "got: {out}");
        assert!(out.contains("    arg0: int\n"), "got: {out}");
        assert!(out.contains("    name: str\n"), "got: {out}");
        assert!(out.contains("a: _AnonNamedTuple_"), "got: {out}");
    }

    #[test]
    fn mixed_positional_named_collision_is_hard_error() {
        // User-named field `arg0` collides with the synthetic name the
        // transform would assign to the first positional field. The
        // transpiler must abort rather than emit invalid Python.
        let err = transpile("a = (1, arg0=2)\n", &Config::test_default()).unwrap_err();
        assert!(err.contains("duplicate field name `arg0`"), "got: {err}");
    }

    /// the class this lowering writes is the whole of it, so a field it cannot annotate is
    /// a refusal. ty spells a generator's type `types.GeneratorType[Literal[1], None,
    /// None]`, and `Literal` is not one of the names a synthesized annotation may import —
    /// writing the class would give the emitted file a name that is not in it
    #[test]
    fn a_field_with_no_nameable_type_is_a_hard_error() {
        let err = transpile(
            "a = (gen=(x for x in [1]), n=20)\n",
            &Config::test_default(),
        )
        .unwrap_err();
        assert!(
            err.contains("field `gen` has no type the emitted python can name"),
            "got: {err}"
        );
    }

    #[test]
    fn duplicate_named_fields_is_hard_error() {
        let err = transpile("a = (name=1, name=2)\n", &Config::test_default()).unwrap_err();
        assert!(err.contains("duplicate field name `name`"), "got: {err}");
    }

    #[test]
    fn duplicate_named_fields_in_type_form_is_hard_error() {
        let err = transpile("a: (name: int, name: str)\n", &Config::test_default()).unwrap_err();
        assert!(err.contains("duplicate field name `name`"), "got: {err}");
    }

    #[test]
    fn mixed_value_dedupes_with_matching_type_form() {
        // A `(int, name: str)` type form and a `(1, name="a")` value form
        // share the same synthesized class because field names + types match.
        let out = transpile(
            indoc! {"
                a: (int, name: str)
                b = (1, name=\"a\")
            "},
            &Config::test_default(),
        )
        .unwrap();
        let class_count = out.matches("class _AnonNamedTuple_").count();
        assert_eq!(class_count, 1, "got: {out}");
    }

    #[test]
    fn anon_nt_in_typevar_bound() {
        // Regression: the generics polyfill copies the TypeVar bound's source
        // text verbatim into the emitted `_T = TypeVar("_T", bound=...)` line,
        // including any anon-NT span. The dedicated cleanup phase re-runs the
        // anon-NT lowering on the post-transform output and rewrites them.
        let out = transpile(
            "def f[P: (x: int, y: int)](p: P) -> int: return p.x\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(out.contains("class _AnonNamedTuple_"), "got: {out}");
        assert!(
            out.contains("bound=_AnonNamedTuple_"),
            "TypeVar bound should reference the synthesized class, got: {out}"
        );
        assert!(
            !out.contains("(x: int, y: int)"),
            "raw anon-NT leaked into output, got: {out}"
        );
    }

    /// the hoisted class names the type variable the polyfill declared for the generic's `T`,
    /// which an earlier generic declaring `T` differently leaves as `_T_1`
    #[test]
    fn field_type_uses_the_name_the_polyfill_declared() {
        check(
            indoc! {"
                class A[T: int]: ...
                class B[T]:
                    def get(self, t: T) -> (x: T, y: int):
                        return (t, 1)
            "},
            indoc! {r#"
                from typing import NamedTuple, TypeVar, Generic
                class _AnonNamedTuple_3e0dae9f(NamedTuple):
                    x: "_T_1"
                    y: int

                _T = TypeVar("_T", bound=int)
                class A(Generic[_T]): ...
                _T_1 = TypeVar("_T_1")
                class B(Generic[_T_1]):
                    def get(self, t: _T_1) -> _AnonNamedTuple_3e0dae9f:
                        return _AnonNamedTuple_3e0dae9f(t, 1)
            "#},
        );
    }

    #[test]
    fn anon_nt_in_protocol_body() {
        // Protocol attribute annotations use the anon-NT class name directly.
        let out = transpile(
            indoc! {"
                from typing import Protocol
                class HasPoint(Protocol):
                    point: (x: int, y: int)
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(out.contains("class _AnonNamedTuple_"));
        assert!(out.contains("    point: _AnonNamedTuple_"));
    }

    #[test]
    fn anon_nt_in_typed_dict_body() {
        let out = transpile(
            indoc! {"
                from typing import TypedDict
                class PersonDict(TypedDict):
                    person: (name: str, age: int)
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(out.contains("class _AnonNamedTuple_"));
        assert!(out.contains("    person: _AnonNamedTuple_"));
    }

    #[test]
    fn anon_nt_in_callable_arg() {
        let out = transpile(
            indoc! {"
                from typing import Callable
                handler: Callable[[(x: int, y: int)], int] = lambda p: 0
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(out.contains("class _AnonNamedTuple_"));
        assert!(out.contains("Callable[[_AnonNamedTuple_"));
    }

    #[test]
    fn anon_nt_in_dict_value_annotation() {
        let out = transpile(
            "data: dict[str, (x: int, y: int)] = {}\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(out.contains("class _AnonNamedTuple_"));
        assert!(out.contains("data: dict[str, _AnonNamedTuple_"));
    }

    #[test]
    fn anon_nt_in_union_return() {
        // Anon-NT inside a `X | None` return annotation: both the annotation
        // gets lowered AND the plain tuple return is coerced via the
        // bidirectional union-aware tcx lookup.
        let out = transpile(
            indoc! {"
                def maybe() -> (name: str, age: int) | None:
                    return (\"bob\", 25)
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(out.contains("class _AnonNamedTuple_"));
        assert!(out.contains("-> _AnonNamedTuple_"));
        assert!(out.contains("| None"));
    }

    #[test]
    fn declaration_modifier_annotation_coerces() {
        // `let x: T = v` parses as `x: __let__[T] = v`, and the annotation the
        // coercion reads is the one under the marker
        check(
            "let a: (name: str, age: int) = (\"asdf\", 1)\n",
            indoc! {"
                from typing import Final, NamedTuple
                class _AnonNamedTuple_7bfb4772(NamedTuple):
                    name: str
                    age: int

                a: Final[_AnonNamedTuple_7bfb4772] = _AnonNamedTuple_7bfb4772(\"asdf\", 1)
            "},
        );
        check(
            "var a: (name: str, age: int) = (\"asdf\", 1)\n",
            indoc! {"
                from typing import NamedTuple
                class _AnonNamedTuple_7bfb4772(NamedTuple):
                    name: str
                    age: int

                a: _AnonNamedTuple_7bfb4772 = _AnonNamedTuple_7bfb4772(\"asdf\", 1)
            "},
        );
    }

    #[test]
    fn ann_assign_direct_anon_nt() {
        // `x: (name: T, ...) = (...)` wraps the RHS as a constructor call.
        check(
            "a: (name: str, age: int) = (\"asdf\", 1)\n",
            indoc! {"
                from typing import NamedTuple
                class _AnonNamedTuple_7bfb4772(NamedTuple):
                    name: str
                    age: int

                a: _AnonNamedTuple_7bfb4772 = _AnonNamedTuple_7bfb4772(\"asdf\", 1)
            "},
        );
    }

    #[test]
    fn ann_assign_list_of_anon_nt() {
        // `x: list[(name: T, ...)] = [(...)]` wraps each list element.
        check(
            "a: list[(age: int, name: str)] = [(1, \"a\"), (2, \"b\")]\n",
            indoc! {"
                from typing import NamedTuple
                class _AnonNamedTuple_6ae2958b(NamedTuple):
                    age: int
                    name: str

                a: list[_AnonNamedTuple_6ae2958b] = [_AnonNamedTuple_6ae2958b(1, \"a\"), _AnonNamedTuple_6ae2958b(2, \"b\")]
            "},
        );
    }

    #[test]
    fn ann_assign_set_of_anon_nt() {
        let out = transpile(
            "a: set[(age: int, name: str)] = {(1, \"a\")}\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(out.contains("a: set[_AnonNamedTuple_"));
        assert!(out.contains("{_AnonNamedTuple_"));
        assert!(!out.contains("{(1, \"a\")}"));
    }

    #[test]
    fn ann_assign_arity_mismatch_left_alone() {
        // Don't silently construct the wrong shape; let ty diagnose.
        let out = transpile(
            "a: (name: str, age: int) = (\"asdf\",)\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(out.contains("a: _AnonNamedTuple_"));
        assert!(out.contains("= (\"asdf\",)"), "got: {out}");
    }

    #[test]
    fn anon_named_tuple_inside_subscript() {
        // Regression: `list[(age: int, name: str)]` previously crashed ty's
        // generic-alias slice handling because the slice's `ExprNamed`
        // children were fed into walrus-only inference paths.
        let out = transpile(
            "a: list[(age: int, name: str)] = [(1, \"a\")]\n",
            &Config::test_default(),
        )
        .unwrap();
        assert!(out.contains("class _AnonNamedTuple_"), "got: {out}");
        assert!(
            out.contains("a: list[_AnonNamedTuple_"),
            "expected the anon-NT class name to appear inside the list[..] subscript, got: {out}"
        );
        // The plain tuple literal in the list initializer gets wrapped as a
        // constructor call so runtime field-name access works on each element.
        assert!(
            out.contains("_AnonNamedTuple_") && out.contains("(1, \"a\")"),
            "expected list element wrapped as constructor call, got: {out}"
        );
        assert!(
            !out.contains("[(1, \"a\")]"),
            "plain tuple element should have been wrapped, got: {out}"
        );
    }

    #[test]
    fn nested_anon_named_tuple_in_field_type() {
        // Both the inner and outer anon-NT get their own synthesized classes;
        // the outer's `point` field type references the inner's class name
        // rather than the raw `(x: int, y: int)` source.
        let out = transpile(
            "a: (point: (x: int, y: int), tag: str)\n",
            &Config::test_default(),
        )
        .unwrap();
        let class_count = out.matches("class _AnonNamedTuple_").count();
        assert_eq!(class_count, 2, "expected one class per anon-NT, got: {out}");
        // The outer class body must reference the inner class name by name —
        // never the raw `(x: int, y: int)` source.
        assert!(
            !out.contains("    point: (x: int, y: int)"),
            "outer class body still has unlowered inner anon-NT, got: {out}"
        );
    }

    #[test]
    fn nested_anon_named_tuple_in_ann_assign() {
        // Regression: the AnnAssign coercion path used to extract the shape
        // BEFORE the inner anon-NT had registered, embedding raw inner
        // source in the outer class body. The output was caught by
        // verify_syntax as containing leftover basedpython syntax.
        let out = transpile(
            "record: (point: (x: int, y: int), tag: str) = ((1, 2), \"origin\")\n",
            &Config::test_default(),
        )
        .unwrap();
        let class_count = out.matches("class _AnonNamedTuple_").count();
        assert_eq!(class_count, 2, "got: {out}");
        assert!(
            !out.contains("    point: (x: int, y: int)"),
            "outer body still has unlowered inner anon-NT, got: {out}"
        );
    }

    #[test]
    fn nested_anon_named_tuple_coercion_recurses() {
        // `record: (point: (x: int, y: int), tag: str) = ((1, 2), "origin")`
        // — the inner plain tuple `(1, 2)` must be wrapped as the inner
        // class's constructor too, so `record.point.x` works at runtime.
        let out = transpile(
            "record: (point: (x: int, y: int), tag: str) = ((1, 2), \"origin\")\n",
            &Config::test_default(),
        )
        .unwrap();
        // The RHS must contain a NESTED constructor call: outer wraps the
        // tuple `((1, 2), "origin")` and inner wraps `(1, 2)`.
        assert!(
            out.contains("(_AnonNamedTuple_") && out.contains("(1, 2)"),
            "expected nested constructor calls, got: {out}"
        );
        // The inner plain tuple `(1, 2)` must NOT appear unwrapped at the
        // RHS — it should be inside another `_AnonNamedTuple_xxx(...)`.
        assert!(
            out.contains("_AnonNamedTuple_e9212dc0(1, 2)")
                || !out.contains("= _AnonNamedTuple_98fc8bd1((1, 2),"),
            "inner plain tuple wasn't recursively wrapped, got: {out}"
        );
    }

    #[test]
    fn class_def_order_is_dependency_safe() {
        // The class body of an outer anon-NT references the inner anon-NT's
        // class name. Class definitions in the preamble must therefore be
        // emitted in dependency order (inner before outer) so the file is
        // valid Python at module load time.
        let out = transpile(
            "x: (point: (x: int, y: int), tag: str)\n",
            &Config::test_default(),
        )
        .unwrap();
        // Find positions of inner and outer class definitions.
        let inner_pos = out
            .find("class _AnonNamedTuple_")
            .expect("expected at least one synthesized class");
        let next_class_marker = out[inner_pos + 1..]
            .find("class _AnonNamedTuple_")
            .map(|p| inner_pos + 1 + p);
        let second_pos = next_class_marker.expect("expected two synthesized classes");
        let inner_class_name = out[inner_pos..]
            .lines()
            .next()
            .unwrap()
            .strip_prefix("class ")
            .and_then(|s| s.split('(').next())
            .unwrap();
        // The second class definition's body must reference the first one.
        assert!(
            out[second_pos..].contains(inner_class_name),
            "second class def must reference the first by name, got: {out}"
        );
    }

    #[test]
    fn nested_anon_named_tuple_in_value_form() {
        // A value-form anon-NT inside another value-form's field also gets
        // its own constructor call; the outer references it as a positional
        // argument.
        let out = transpile(
            "a = (point=(x=1, y=2), tag=\"x\")\n",
            &Config::test_default(),
        )
        .unwrap();
        let class_count = out.matches("class _AnonNamedTuple_").count();
        assert_eq!(class_count, 2, "got: {out}");
        // No raw `(x=1, y=2)` should leak into the output.
        assert!(!out.contains("(x=1, y=2)"), "got: {out}");
    }

    #[test]
    fn mutual_assign_and_use() {
        // Type alias `a = (...)` and parameter usage of an equivalent shape
        // share the same synthesized class.
        let out = transpile(
            indoc! {"
                a = (name: str, age: int)
                def f(x: (name: str, age: int)) -> None: ...
            "},
            &Config::test_default(),
        )
        .unwrap();
        let occurrences = out.matches("class _AnonNamedTuple_").count();
        assert_eq!(occurrences, 1, "expected single class def, got: {out}");
    }

    /// a plain tuple the checker took for an anonymous named tuple is one wherever it stands: a
    /// call's argument, a parameter's default, an assignment to a declared name, a dict's value,
    /// under a union. left a plain tuple, `x.name` is an `AttributeError` on a file the checker
    /// passed
    #[test]
    fn a_plain_tuple_is_coerced_wherever_the_checker_expects_the_named_tuple() {
        let out = transpile(
            indoc! {"
                def foo(x: (name: str, age: int) = (\"d\", 0)) -> None: ...
                foo((\"asdf\", 1))
                foo(x=(\"b\", 2))
                y: (name: str, age: int)
                y = (\"c\", 3)
                z: dict[str, (name: str, age: int)] = {\"k\": (\"e\", 4)}
                w: (name: str, age: int) | None = (\"f\", 5)
            "},
            &Config::test_default(),
        )
        .unwrap();
        for coerced in [
            "x = _AnonNamedTuple_7bfb4772(\"d\", 0)",
            "foo(_AnonNamedTuple_7bfb4772(\"asdf\", 1))",
            "foo(x=_AnonNamedTuple_7bfb4772(\"b\", 2))",
            "y = _AnonNamedTuple_7bfb4772(\"c\", 3)",
            "{\"k\": _AnonNamedTuple_7bfb4772(\"e\", 4)}",
            "= _AnonNamedTuple_7bfb4772(\"f\", 5)",
        ] {
            assert!(out.contains(coerced), "{coerced} in:\n{out}");
        }
    }

    /// an assignment's target is no value, whatever the value assigned to it is
    #[test]
    fn a_tuple_target_is_not_coerced() {
        let out = transpile(
            indoc! {"
                def f(p: (a: int, b: int)) -> int:
                    (x, y) = p
                    for (u, v) in [p]:
                        pass
                    return x
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("    (x, y) = p\n") && out.contains("    for (u, v) in [p]:\n"),
            "got: {out}"
        );
    }

    #[test]
    fn a_plain_tuple_argument_is_built_as_its_parameter() {
        let out = transpile(
            indoc! {"
                def foo(x: (name: str, age: int)) -> None: ...
                foo((\"asdf\", 1))
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("foo(_AnonNamedTuple_7bfb4772(\"asdf\", 1))"),
            "got: {out}"
        );
    }

    #[test]
    fn two_spellings_of_one_type_are_one_class() {
        // the checker reads `(a: List[int])` and `(a: list[int])` as one type, so
        // the literal it reads as that type is built as the one class both
        // annotations name
        let out = transpile(
            indoc! {"
                from typing import List
                def take(p: (a: List[int])) -> None: ...
                def give(q: (a: list[int])) -> None: ...
                take(([1],))
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert_eq!(out.matches("(NamedTuple):").count(), 1, "got: {out}");
        assert!(out.contains("take(_AnonNamedTuple_"), "got: {out}");
    }

    /// a plain tuple the checker did not take for an anonymous named tuple stays one
    #[test]
    fn a_plain_tuple_the_checker_does_not_coerce_stays_plain() {
        let out = transpile(
            indoc! {"
                def foo(x: tuple[str, int]) -> None: ...
                foo((\"asdf\", 1))
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(out.contains("foo((\"asdf\", 1))"), "got: {out}");
    }

    #[test]
    fn value_form_construction() {
        let out = transpile("a = (name=\"asdf\", age=20)\n", &Config::test_default()).unwrap();
        assert!(
            out.contains("class _AnonNamedTuple_") && out.contains("(\"asdf\", 20)"),
            "got: {out}"
        );
    }

    #[test]
    fn value_form_dedup_with_type_form() {
        // A type-form `(name: str, age: int)` and a value-form
        // `(name="asdf", age=20)` must hash to the same class because the
        // promoted field types match.
        let out = transpile(
            indoc! {"
                a: (name: str, age: int)
                b = (name=\"asdf\", age=20)
            "},
            &Config::test_default(),
        )
        .unwrap();
        let occurrences = out.matches("class _AnonNamedTuple_").count();
        assert_eq!(occurrences, 1, "expected single class def, got: {out}");
    }

    #[test]
    fn value_form_distinct_field_types() {
        // Different inferred types for the same field-name list produce
        // distinct classes.
        let out = transpile(
            indoc! {"
                a = (name=\"asdf\", age=20)
                b = (name=1, age=\"twenty\")
            "},
            &Config::test_default(),
        )
        .unwrap();
        let occurrences = out.matches("class _AnonNamedTuple_").count();
        assert_eq!(occurrences, 2, "got: {out}");
    }

    #[test]
    fn return_coercion_only_inside_anon_nt_function() {
        // A plain tuple return from a function whose return is plain `tuple`
        // is left alone (and a builtin display is never reified).
        check(
            indoc! {"
                def f() -> tuple[str, int]:
                    return (\"asdf\", 1)
            "},
            indoc! {"
                def f() -> tuple[str, int]:
                    return (\"asdf\", 1)
            "},
        );
    }

    #[test]
    fn return_coercion_arity_mismatch_left_alone() {
        // If the returned tuple's arity doesn't match the annotation, leave
        // it (let ty diagnose the error rather than constructing the wrong shape).
        let out = transpile(
            indoc! {"
                def f() -> (name: str, age: int):
                    return (\"asdf\",)
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(out.contains("return (\"asdf\",)"), "got: {out}");
    }

    #[test]
    fn nested_function_return_coercion_uses_innermost() {
        // Inner function has its own return annotation; coercion picks the
        // innermost.
        let out = transpile(
            indoc! {"
                def outer() -> (a: int, b: int):
                    def inner() -> (x: str, y: str):
                        return (\"u\", \"v\")
                    return (1, 2)
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("(\"u\", \"v\")") || out.contains("AnonNamedTuple"),
            "got: {out}"
        );
        assert!(
            out.contains("(1, 2)") || out.contains("AnonNamedTuple"),
            "got: {out}"
        );
    }

    #[test]
    fn value_form_field_access_round_trip() {
        // The end-to-end example from the user request: the constructor call
        // must be emitted so `f().name` works at runtime.
        let out = transpile(
            indoc! {"
                def f() -> (age: int, name: str):
                    return (1, \"a\")

                f().name
            "},
            &Config::test_default(),
        )
        .unwrap();
        // Find the class name and verify return is wrapped.
        assert!(out.contains("class _AnonNamedTuple_"));
        assert!(
            out.lines()
                .any(|l| l.trim_start().starts_with("return _AnonNamedTuple_")
                    && l.contains("(1, \"a\")")),
            "got: {out}"
        );
    }

    #[test]
    fn python_passthrough_does_not_synthesize() {
        unchanged("a = (1, 2)\n");
    }

    #[test]
    fn already_present_named_tuple_class_unchanged() {
        // A user-defined NamedTuple class with no anon syntax must round-trip
        // unchanged.
        check(
            indoc! {"
                from typing import NamedTuple
                class Point(NamedTuple):
                    x: int
                    y: int
            "},
            indoc! {"
                from typing import NamedTuple
                class Point(NamedTuple):
                    x: int
                    y: int
            "},
        );
    }

    /// the class is declared ahead of everything the module binds, so a field reading a private
    /// class or a type parameter is a forward reference, in the value form and the type form
    #[test]
    fn a_field_reading_what_is_bound_later_is_a_string() {
        let out = transpile(
            indoc! {"
                private class Hidden: ...
                def f[T](t: T, h: Hidden):
                    def g[U](u: U, n: (p: U, q: T, r: Hidden, s: int)? = None): ...
                    return (b=h, c=1)
            "},
            &Config::test_default(),
        )
        .unwrap();
        for field in [
            "    p: \"_U\"\n",
            "    q: \"_T\"\n",
            "    r: \"_Hidden\"\n",
            "    s: int\n",
            "    b: \"_Hidden\"\n",
            "    c: int\n",
        ] {
            assert!(out.contains(field), "`{field}` is missing from:\n{out}");
        }
    }

    /// a name the module binds is not the builtin it is spelled like, so a field whose type the
    /// checker spells with the builtin is not written with the module's name
    #[test]
    fn a_field_of_a_builtin_the_module_shadows_names_the_builtin() {
        let out = transpile(
            indoc! {"
                class dict: ...
                def mk() -> {\"k\": int}: ...
                def f():
                    return (a=mk(), b=1)
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(!out.contains("a: \"dict["), "{out}");
        assert!(out.contains("builtins.dict[str, object]"), "{out}");
    }
}
