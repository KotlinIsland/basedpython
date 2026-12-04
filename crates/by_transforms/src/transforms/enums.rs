//! Lowers based-enum declarations (`enum class Name: ...`) — algebraic sum types —
//! to Python.
//!
//! This is a source→source phase that runs *before* the main `ast_driver`
//! pipeline. The parser represents `enum class Shape:` as a `ClassDef` carrying a
//! synthetic `enum_def` marker decorator, with one nested `ClassDef` per
//! variant (tagged `variant_unit` / `variant_tuple`) and any
//! ordinary members (methods, classmethods, constants) interspersed.
//!
//! Two target shapes:
//!
//! - an enum whose variants are **all unit** (no payloads) and which is not
//!   generic lowers to an idiomatic `enum.Enum` with `auto()` members. this is
//!   the form the reverse transform recognises.
//! - any other enum (one or more payload-carrying variants, or a generic enum)
//!   lowers to a sealed hierarchy: the enum class holds the shared members, and
//!   each variant becomes a module-level **subclass** of the enum (`@final`
//!   frozen `@dataclass` for payload variants, a singleton instance for unit
//!   variants), attached back as `Name.Variant`. subclassing is what makes the
//!   enum's methods dispatch on the variants.
//!
//! Member bodies are copied verbatim from the source so any basedpython syntax
//! they contain (intersection types, `?.`, match arms, …) survives to be
//! lowered by the downstream `ast_driver` passes. The phase emits the small set
//! of imports it needs (`enum`/`dataclasses`/`typing`) as a deduplicated
//! prologue.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use ruff_python_ast::helpers::{ENUM_DEF_MARKER, VARIANT_TUPLE_MARKER, VARIANT_UNIT_MARKER};
use ruff_python_ast::{Expr, PySourceType, PythonVersion, Stmt, StmtClassDef};
use ruff_python_parser::parse_unchecked_source;
use ruff_text_size::{Ranged, TextLen, TextRange, TextSize};

use super::repeated_underscore::{CodeNames, WrittenNames};
use super::source_util::{is_synthetic_decorator, line_indent, line_start};
use crate::Config;
use crate::columns::Runs;
use crate::source_map::Replacement;

/// Result of the enum-lowering phase: the rewritten source and an output-line →
/// original-`.by`-line table (`None` for generated lines).
pub(crate) struct EnumLowering<'a> {
    pub(crate) output: Cow<'a, str>,
    pub(crate) line_map: Vec<Option<u32>>,
    /// the output's columns against the source, when the output is not the source
    pub(crate) columns: Option<Runs>,
    pub(crate) errors: Vec<String>,
}

/// Lower every module-level `enum` declaration in `source`. Returns the source
/// unchanged (borrowed) when there are no based enums or the source fails to
/// parse — in which case the normal pipeline surfaces the parse error.
pub(crate) fn lower<'a>(source: &'a str, config: &Config) -> EnumLowering<'a> {
    let parsed = parse_unchecked_source(source, PySourceType::BasedPython);
    if !parsed.errors().is_empty() {
        return borrowed(source);
    }
    let suite = parsed.suite();

    // nested enums are not supported: their variant classes would escape to
    // module scope. flag them rather than lower them incorrectly.
    let mut errors = Vec::new();
    check_no_nested_enums(suite, source, false, &mut errors);
    if !errors.is_empty() {
        return EnumLowering {
            output: Cow::Borrowed(source),
            line_map: Vec::new(),
            columns: None,
            errors,
        };
    }

    let enums: Vec<&StmtClassDef> = suite
        .iter()
        .filter_map(|s| match s {
            Stmt::ClassDef(c) if is_enum_def(c, source) => Some(c),
            _ => None,
        })
        .collect();
    if enums.is_empty() {
        return borrowed(source);
    }

    // validate the variants. every enum needs at least one; variant names must
    // be unique *within an enum* (they lower to variant subclasses, so a
    // collision would clash — but `A.Foo` and `B.Foo` in different enums are
    // distinct);
    // and a variant's defaulted fields must come last (a
    // default-before-required field is a dataclass error at import time)
    for enum_def in &enums {
        let (variants, _) = partition(enum_def, source);
        if variants.is_empty() {
            errors.push(format!(
                "`enum class {}` must declare at least one variant",
                enum_def.name
            ));
        }
        let mut seen_variants: BTreeSet<String> = BTreeSet::new();
        for variant in &variants {
            if !seen_variants.insert(variant.name.clone()) {
                errors.push(format!(
                    "variant `{}` is declared more than once; variant names must be unique within an `enum class`",
                    variant.name
                ));
            }
            let mut seen_default = false;
            for field in &variant.fields {
                if field.default_src.is_some() {
                    seen_default = true;
                } else if seen_default {
                    errors.push(format!(
                        "field `{}` without a default follows a defaulted field in variant `{}`; defaulted fields must come last",
                        field.name, variant.name
                    ));
                }
            }
        }
    }
    if !errors.is_empty() {
        return EnumLowering {
            output: Cow::Borrowed(source),
            line_map: Vec::new(),
            columns: None,
            errors,
        };
    }

    let code = CodeNames::of(suite);
    let mut imports = ImportSet::new(WrittenNames::new(source).with_code(&code));
    let mut out = Out::default();

    // a sealed hierarchy is mutually recursive (base methods reference variants
    // and the union alias; recursive enums reference themselves), so annotations
    // must be lazy. emit `from __future__ import annotations` and skip the
    // user's own leading copy if they wrote one. a stub's annotations are never
    // evaluated, so it gets neither
    let future_skip = if config.is_stub {
        None
    } else {
        leading_future_skip(suite, source)
    };
    let mut cursor = future_skip.unwrap_or_default();
    for enum_def in &enums {
        out.push_verbatim(source, TextRange::new(cursor, enum_def.range().start()));
        emit_enum(&mut out, source, enum_def, &mut imports, config);
        cursor = enum_def.range().end();
    }
    out.push_verbatim(source, TextRange::new(cursor, source.text_len()));
    // closes out a last line the source left unterminated, so the map has an
    // entry per line of the body and not per `\n` in it
    let out_runs = out.runs.clone();
    let (body, body_map) = out.finish();

    // prologue: the `__future__` import (always first) then the deduplicated
    // imports the lowered classes need, prepended ahead of the rewritten body
    let prologue = if config.is_stub {
        imports.render()
    } else {
        format!("from __future__ import annotations\n{}", imports.render())
    };
    let mut text = String::with_capacity(prologue.len() + body.len());
    let mut line_map = Vec::with_capacity(body_map.len());
    for _ in prologue.bytes().filter(|&b| b == b'\n') {
        line_map.push(None);
    }
    text.push_str(&prologue);
    text.push_str(&body);
    line_map.extend(body_map);

    let mut whole = Replacement::generated(&prologue, 0);
    whole.append(&out_runs);
    let (described, columns) = crate::columns::edited(source, &[(0, source.len(), whole)]);
    debug_assert_eq!(described, text, "the columns describe the text written");

    EnumLowering {
        output: Cow::Owned(text),
        line_map,
        columns: Some(columns),
        errors: Vec::new(),
    }
}

fn borrowed(source: &str) -> EnumLowering<'_> {
    EnumLowering {
        output: Cow::Borrowed(source),
        line_map: Vec::new(),
        columns: None,
        errors: Vec::new(),
    }
}

/// If the module's first statement is `from __future__ import annotations`,
/// return the offset just past its trailing newline, so the rewrite can skip
/// re-emitting it (the prologue emits its own copy first).
fn leading_future_skip(suite: &[Stmt], source: &str) -> Option<TextSize> {
    let Some(Stmt::ImportFrom(node)) = suite.first() else {
        return None;
    };
    if node.module.as_deref() != Some("__future__")
        || !node.names.iter().any(|a| a.name.as_str() == "annotations")
    {
        return None;
    }
    let end = usize::from(node.range().end());
    // advance past the trailing newline so the body copy starts on the next line
    let skip = source[end..]
        .find('\n')
        .map_or(source.len(), |i| end + i + 1);
    TextSize::try_from(skip).ok()
}

/// True when `class` carries the synthetic [`ENUM_DEF_MARKER`] decorator.
fn is_enum_def(class: &StmtClassDef, source: &str) -> bool {
    has_marker(class, source, ENUM_DEF_MARKER)
}

fn has_marker(class: &StmtClassDef, source: &str, marker: &str) -> bool {
    class.decorator_list.iter().any(|dec| {
        is_synthetic_decorator(source, dec)
            && matches!(&dec.expression, Expr::Name(n) if n.id.as_str() == marker)
    })
}

/// The visibility keyword prefix (`"private "` / `"export "`) to emit ahead of
/// the enum's synthesized `class` line, or `""` for the default. `public` is
/// normalized to the `export` marker by the parser.
fn enum_visibility_prefix(class: &StmtClassDef, source: &str) -> &'static str {
    if has_marker(class, source, "private") {
        "private "
    } else if has_marker(class, source, "export") {
        "export "
    } else {
        ""
    }
}

fn check_no_nested_enums(body: &[Stmt], source: &str, nested: bool, errors: &mut Vec<String>) {
    for stmt in body {
        match stmt {
            Stmt::ClassDef(c) if is_enum_def(c, source) => {
                if nested {
                    errors
                        .push("`enum` declarations are only supported at module level".to_string());
                }
                // an enum body holds variant classes, never further enums
            }
            Stmt::ClassDef(c) => check_no_nested_enums(&c.body, source, true, errors),
            Stmt::FunctionDef(f) => check_no_nested_enums(&f.body, source, true, errors),
            Stmt::If(node) => {
                check_no_nested_enums(&node.body, source, true, errors);
                for clause in &node.elif_else_clauses {
                    check_no_nested_enums(&clause.body, source, true, errors);
                }
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VariantKind {
    Unit,
    Tuple,
}

struct Field {
    name: String,
    type_src: String,
    default_src: Option<String>,
}

struct Variant {
    name: String,
    kind: VariantKind,
    fields: Vec<Field>,
    indent: String,
}

/// Partition an enum body into variants and ordinary members (the latter kept
/// as source ranges so they can be copied verbatim).
fn partition<'a>(class: &'a StmtClassDef, source: &str) -> (Vec<Variant>, Vec<&'a Stmt>) {
    let mut variants = Vec::new();
    let mut members = Vec::new();
    for stmt in &class.body {
        if let Stmt::ClassDef(c) = stmt
            && let Some(kind) = variant_kind(c, source)
        {
            variants.push(extract_variant(c, source, kind));
        } else {
            members.push(stmt);
        }
    }
    (variants, members)
}

fn variant_kind(class: &StmtClassDef, source: &str) -> Option<VariantKind> {
    if has_marker(class, source, VARIANT_UNIT_MARKER) {
        Some(VariantKind::Unit)
    } else if has_marker(class, source, VARIANT_TUPLE_MARKER) {
        Some(VariantKind::Tuple)
    } else {
        None
    }
}

fn extract_variant(class: &StmtClassDef, source: &str, kind: VariantKind) -> Variant {
    let mut fields = Vec::new();
    for stmt in &class.body {
        if let Stmt::AnnAssign(a) = stmt {
            let name = match a.target.as_ref() {
                Expr::Name(n) => n.id.to_string(),
                _ => continue,
            };
            let type_src = slice(source, a.annotation.range()).to_string();
            let default_src = a
                .value
                .as_ref()
                .map(|v| slice(source, v.range()).to_string());
            fields.push(Field {
                name,
                type_src,
                default_src,
            });
        }
    }
    Variant {
        name: class.name.to_string(),
        kind,
        fields,
        indent: line_indent(source, class.range().start()).to_string(),
    }
}

/// Emit the lowered form of one enum into `out`, recording the imports it needs.
fn emit_enum(
    out: &mut Out,
    source: &str,
    class: &StmtClassDef,
    imports: &mut ImportSet,
    config: &Config,
) {
    let (variants, members) = partition(class, source);
    let name = class.name.as_str();
    let is_generic = class.type_params.is_some();

    // a `private`/`export` modifier on the enum (`private enum class E:`) rides
    // through as a keyword prefix on the synthesized base class: phase-1's
    // `modifiers` pass then renames every module-level reference to the private
    // name (variant bases `class _E_V(E)`, attachments `E.V`) or registers the
    // export in `__all__` — the enum owns no visibility logic of its own.
    // each emitter derives the prefix from the class it already has

    // `is_all_unit_enum` is the shared predicate with ty (it models such enums
    // as idiomatic `Enum`s): all variants unit AND no assignment members —
    // python's `Enum` would turn a class-body constant into a *member*,
    // silently diverging from the constant semantics the checker models
    if class.is_all_unit_enum() && !is_generic {
        let vis = enum_visibility_prefix(class, source);
        emit_plain_enum(out, source, name, vis, &variants, &members, imports);
    } else {
        emit_sealed_hierarchy(out, source, class, &variants, &members, imports, config);
    }

    // the replaced source range excludes its trailing newline, so the lowered
    // text must too — the following source byte (a `\n`, or EOF) provides the
    // line break. this keeps a single newline at the splice boundary
    out.pop_trailing_newline();
}

/// `enum class Color: case Red, Green` → `class Color(Enum): Red = auto(); Green = auto()`.
fn emit_plain_enum(
    out: &mut Out,
    source: &str,
    name: &str,
    vis: &str,
    variants: &[Variant],
    members: &[&Stmt],
    imports: &mut ImportSet,
) {
    let enum_ = imports.add("enum", "Enum");
    let auto = imports.add("enum", "auto");

    out.push_gen(&format!("{vis}class {name}({enum_}):\n"));
    for variant in variants {
        out.push_gen(&format!("{}{} = {auto}()\n", variant.indent, variant.name));
    }
    for member in members {
        emit_member(out, source, member);
    }
    if variants.is_empty() && members.is_empty() {
        out.push_gen("    pass\n");
    }
}

/// Emit a payload-bearing based enum as an enum class plus one **module-level
/// subclass per variant**, each attached back as a class attribute so it is
/// reached qualified — `A.Foo(1)`, `A.Baz`. subclassing the enum is what makes
/// methods/classmethods/properties defined on the enum body dispatch on the
/// variants (a variant *is* an enum), and matches ty's model where a variant
/// instance is a subtype of the enum. payload variants are frozen dataclasses;
/// unit variants are singleton values.
///
/// variants must be module-level (not nested in the enum body) because a class
/// cannot subclass another class while the latter's body is still executing.
fn emit_sealed_hierarchy(
    out: &mut Out,
    source: &str,
    class: &StmtClassDef,
    variants: &[Variant],
    members: &[&Stmt],
    imports: &mut ImportSet,
    config: &Config,
) {
    // visibility prefix derived from the class (see `lower`): `private`/`export`
    // ride through to phase-1's `modifiers` pass on the synthesized base line
    let vis = enum_visibility_prefix(class, source);
    // payload variants lower to `@final` frozen dataclasses; unit variants are
    // plain singleton values needing neither import
    if variants.iter().any(|v| v.kind != VariantKind::Unit) {
        imports.add("typing", "final");
        imports.add("dataclasses", "dataclass");
    }

    let name = class.name.as_str();
    // declaration form (`[T: bound]`) — valid where a class is *declared*; the
    // generics pass lowers these to mangled `TypeVar`s
    let params = class
        .type_params
        .as_ref()
        .map(|tp| slice(source, tp.range()).to_string())
        .unwrap_or_default();

    out.push_gen(&format!("{vis}class {name}{params}:\n"));
    // each variant is *declared* in the body and *assigned* below it. the
    // assignment is what the runtime needs; the declaration is what lets a
    // reader — and the checker — see that `Shape.Point` is a value and
    // `Shape.Circle` a class, which an assignment from outside the body does
    // not say. the annotations are strings (the lowering emits `from __future__
    // import annotations`), so naming a class defined further down costs
    // nothing at run time
    if !variants.is_empty() {
        let class_var = imports.add("typing", "ClassVar");
        for variant in variants {
            let variant_class = variant_class_name(source, name, &variant.name);
            let declared = match variant.kind {
                // a payload variant is the class its call constructs
                VariantKind::Tuple => format!("{}[{variant_class}]", imports.builtin("type")),
                // a unit variant is the one instance of its class
                VariantKind::Unit => variant_class,
            };
            out.push_gen(&format!("    {}: {class_var}[{declared}]\n", variant.name));
        }
    }
    // ordinary members (methods, classmethods, constants) — copied verbatim,
    // already indented under the enum in the source. they may refer to variants
    // (`A.Foo`) freely: the references resolve lazily at call time, by which
    // point the attachments below have run
    for member in members {
        emit_member(out, source, member);
    }
    if members.is_empty() && variants.is_empty() {
        out.push_gen("    pass\n");
    }
    // variant subclasses, emitted at module level and attached to the enum
    for variant in variants {
        out.push_gen("\n");
        emit_variant_class(out, source, name, variant, imports, config);
    }
}

/// the module-level name a variant's subclass is bound to.
///
/// a module that spells `_Shape_Circle` itself — a class of its own by that name —
/// gets a different one, because the lowering binds this name at module scope and
/// would otherwise replace what the author wrote there without saying so. the name
/// is derived rather than carried, so every place that needs it asks for it here
/// and they cannot drift apart
fn variant_class_name(source: &str, enum_name: &str, variant: &str) -> String {
    super::repeated_underscore::WrittenNames::new(source).fresh(&format!("_{enum_name}_{variant}"))
}

/// Emit one variant as a module-level subclass of the enum and attach it (or, for
/// a unit variant, its singleton instance) as `EnumName.Variant`.
///
/// A stub gets the subclass alone. The attachment and the name reset run as the
/// module does, and the enum's body already declares `EnumName.Variant` to a
/// checker
fn emit_variant_class(
    out: &mut Out,
    source: &str,
    enum_name: &str,
    variant: &Variant,
    imports: &mut ImportSet,
    config: &Config,
) {
    // a private module-level name holds the subclass; the public binding is the
    // attached `EnumName.Variant`
    let mangled = variant_class_name(source, enum_name, &variant.name);
    match variant.kind {
        VariantKind::Unit => {
            // a payload-less variant is a *value*, not a class — `A.Baz` is the
            // singleton itself (like a Rust/Swift unit variant or a Python enum
            // member), matched as `case A.Baz:`. `__repr__` is the bare name
            out.push_gen(&format!("class {mangled}({enum_name}):\n"));
            out.push_gen("    __slots__ = ()\n");
            out.push_gen("    def ");
            out.push_helper_name("__repr__");
            out.push_gen(&format!("(self): return {:?}\n", variant.name));
            // the singleton is reachable only as `Enum.Variant`, and its class is
            // not — so `copy`/`pickle` would rebuild it as a second instance (or
            // fail outright) unless it reduces to that path. a `__reduce__`
            // returning a name makes both return the original object, which is
            // what the idiomatic `Enum` lowering of an all-unit enum already does
            out.push_gen("    def ");
            out.push_helper_name("__reduce__");
            out.push_gen(&format!(
                "(self): return {}(self).__qualname__\n",
                imports.builtin("type")
            ));
            if !config.is_stub {
                emit_variant_name_reset(out, enum_name, &variant.name, &mangled);
                out.push_gen(&format!("{enum_name}.{} = {mangled}()\n", variant.name));
            }
        }
        VariantKind::Tuple => {
            // `slots=True` is a dataclass option only on python 3.10+; a frozen
            // dataclass already blocks attribute mutation, so on older targets
            // we simply omit it
            let slots = if config.min_version >= PythonVersion::PY310 {
                ", slots=True"
            } else {
                ""
            };
            let final_ = imports.add("typing", "final");
            let dataclass = imports.add("dataclasses", "dataclass");
            out.push_gen(&format!("@{final_}\n"));
            out.push_gen(&format!("@{dataclass}(frozen=True{slots})\n"));
            out.push_gen(&format!("class {mangled}({enum_name}):\n"));
            if variant.fields.is_empty() {
                // a zero-field payload variant (`A()`) is a valid
                // no-argument constructor; emit a body so the class is valid
                out.push_gen("    pass\n");
            }
            for field in &variant.fields {
                match &field.default_src {
                    Some(default) => out.push_gen(&format!(
                        "    {}: {} = {}\n",
                        field.name, field.type_src, default
                    )),
                    None => {
                        out.push_gen(&format!("    {}: {}\n", field.name, field.type_src));
                    }
                }
            }
            if !config.is_stub {
                emit_variant_name_reset(out, enum_name, &variant.name, &mangled);
                out.push_gen(&format!("{enum_name}.{} = {mangled}\n", variant.name));
            }
        }
    }
}

/// Reset a variant subclass's `__name__`/`__qualname__` from the private mangled
/// name (`_Enum_Variant`) to the public qualified form (`Enum.Variant`), so
/// dataclass `repr` and `type(x).__name__` read naturally rather than leaking
/// the internal name.
///
/// The qualified half is built from the enum's *own* `__qualname__` rather than
/// spelled out, because it is also the path `copy` and `pickle` resolve a
/// variant through: a `private enum class` is renamed to `_Enum` by a later
/// pass, and a literal `"Enum.Variant"` would then name nothing.
fn emit_variant_name_reset(out: &mut Out, enum_name: &str, variant: &str, mangled: &str) {
    out.push_gen(&format!("{mangled}.__name__ = {variant:?}\n"));
    out.push_gen(&format!(
        "{mangled}.__qualname__ = {enum_name}.__qualname__ + {:?}\n",
        format!(".{variant}")
    ));
}

/// Copy a member statement verbatim (including its indentation and any
/// decorators), preserving its source-line origins in the map.
fn emit_member(out: &mut Out, source: &str, stmt: &Stmt) {
    let start = line_start(source, member_start(stmt));
    let end = stmt.range().end();
    out.push_verbatim(source, TextRange::new(start, end));
    if !out.text.ends_with('\n') {
        out.push_gen("\n");
    }
}

/// Start offset of a statement including any leading decorators.
fn member_start(stmt: &Stmt) -> TextSize {
    let decorators = match stmt {
        Stmt::FunctionDef(f) => f.decorator_list.first(),
        Stmt::ClassDef(c) => c.decorator_list.first(),
        _ => None,
    };
    match decorators {
        Some(dec) => dec.range().start().min(stmt.range().start()),
        None => stmt.range().start(),
    }
}

fn slice(source: &str, range: TextRange) -> &str {
    &source[usize::from(range.start())..usize::from(range.end())]
}

fn line_of(source: &str, offset: TextSize) -> u32 {
    u32::try_from(
        source[..usize::from(offset)]
            .bytes()
            .filter(|&b| b == b'\n')
            .count(),
    )
    .unwrap_or(0)
}

/// Accumulates the rewritten output text alongside its per-line origin map.
///
/// Entries land as lines are *completed*, because that is the only moment the
/// accumulator knows a line is over: text arrives in fragments, and a fragment
/// boundary is not a line boundary. So the last line of a text nothing
/// terminated has no entry until [`Out::finish`] adds it — and it needs one,
/// because that line exists and the map is indexed by line, not by `\n`.
///
/// Whether a line is open is not tracked, because the text already says so: one
/// is open exactly when the text is non-empty and does not end in a `\n`. Only
/// which `.by` line is behind it has to be remembered.
#[derive(Default)]
struct Out {
    text: String,
    /// `text`, as the runs of the source it copies and of what it generates
    runs: Replacement,
    /// one entry per *completed* output line (i.e. per `\n` emitted); the last
    /// line of an unterminated output is added by [`Out::finish`]
    line_map: Vec<Option<u32>>,
    /// `.by` line behind the open line, if there is one and it has an origin
    open_origin: Option<u32>,
}

impl Out {
    /// Append generated text whose lines have no `.by` origin.
    fn push_gen(&mut self, s: &str) {
        self.runs.push_generated(s, 0);
        for ch in s.chars() {
            self.text.push(ch);
            if ch == '\n' {
                self.line_map.push(None);
            }
        }
        // anything left open by generated text is generated too
        self.open_origin = None;
    }

    /// appends the name of a function the lowering writes for itself, on a line it began
    fn push_helper_name(&mut self, name: &str) {
        self.runs.push_function(name, 0, crate::functions::HELPER);
        self.text.push_str(name);
    }

    /// Drop a single trailing newline (and its map entry) if present.
    fn pop_trailing_newline(&mut self) {
        if self.text.ends_with('\n') {
            self.text.pop();
            self.runs.pop_newline();
            // the line is not gone, only unterminated again: its entry goes back
            // to being the open line's, for whatever closes the line to push
            self.open_origin = self.line_map.pop().flatten();
        }
    }

    /// Append a verbatim copy of `source[range]`, mapping each completed line
    /// back to the source line it came from.
    fn push_verbatim(&mut self, source: &str, range: TextRange) {
        if range.is_empty() {
            return;
        }
        self.runs
            .push_source(source, usize::from(range.start()), usize::from(range.end()));
        let mut src_line = line_of(source, range.start());
        for ch in slice(source, range).chars() {
            self.text.push(ch);
            if ch == '\n' {
                self.line_map.push(Some(src_line));
                src_line += 1;
            }
        }
        self.open_origin = Some(src_line);
    }

    /// The finished text and a map with one entry per line of it, the last line
    /// included whether or not anything terminated it.
    fn finish(mut self) -> (String, Vec<Option<u32>>) {
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            self.line_map.push(self.open_origin);
        }
        (self.text, self.line_map)
    }
}

/// A small set of `from <module> import <name>` requests, deduplicated and
/// merged per module.
struct ImportSet<'a> {
    written: WrittenNames<'a>,
    modules: BTreeMap<&'static str, Vec<&'static str>>,
}

impl<'a> ImportSet<'a> {
    fn new(written: WrittenNames<'a>) -> Self {
        Self {
            written,
            modules: BTreeMap::new(),
        }
    }

    /// ask for `name` from `module`, answering the name the lowering writes it under
    fn add(&mut self, module: &'static str, name: &'static str) -> String {
        let names = self.modules.entry(module).or_default();
        if !names.contains(&name) {
            names.push(name);
        }
        self.written.imported(module, name)
    }

    /// the name the lowering writes `name`, a builtin, under
    fn builtin(&self, name: &str) -> String {
        self.written.builtin(name)
    }

    fn render(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        for (module, names) in &self.modules {
            let _ = writeln!(out, "{}", self.written.import_from(module, names));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use crate::{Config, PythonVersion, transpile};
    use indoc::indoc;

    fn check(input: &str, expected: &str) {
        assert_eq!(transpile(input, &Config::test_default()).unwrap(), expected);
    }

    /// Transpile targeting a specific minimum version (clean native PEP 695 at
    /// 3.13, no generics polyfill).
    fn check_at(input: &str, min_version: PythonVersion, expected: &str) {
        let config = Config {
            min_version,
            ..Config::test_default()
        };
        assert_eq!(transpile(input, &config).unwrap(), expected);
    }

    #[test]
    fn all_unit_lowers_to_enum() {
        // one `case` line may declare several comma-separated variants
        check(
            indoc! {"
                enum class Color:
                    case Red, Green
                    case Blue
            "},
            indoc! {"
                from __future__ import annotations
                from enum import Enum, auto
                class Color(Enum):
                    Red = auto()
                    Green = auto()
                    Blue = auto()
            "},
        );
    }

    #[test]
    fn export_enum_registers_in_all() {
        // `export enum class` rides through as an `export class` prefix on the
        // synthesized enum, so phase-1's modifiers pass registers it in `__all__`
        check(
            indoc! {"
                export enum class Color:
                    case Red, Green
            "},
            indoc! {"
                from __future__ import annotations
                from enum import Enum, auto
                class Color(Enum):
                    Red = auto()
                    Green = auto()
                __all__ = [\"Color\"]
            "},
        );
    }

    #[test]
    fn private_enum_renames_whole_hierarchy() {
        // `private enum class` becomes a `private class` prefix; modifiers renames
        // the declaration *and* every module-level reference (the variant bases and
        // attachments the enum synthesized), so the private name stays consistent.
        // that includes the `__qualname__` reset, which is why it reads the enum's
        // own qualname instead of spelling the surface name: `copy` and `pickle`
        // resolve a variant through that path and `Shape` is not a module binding
        check(
            indoc! {"
                private enum class Shape:
                    case Circle(radius: int)
            "},
            indoc! {"
                from __future__ import annotations
                from dataclasses import dataclass
                from typing import final, ClassVar
                class _Shape:
                    Circle: ClassVar[type[_Shape_Circle]]

                @final
                @dataclass(frozen=True, slots=True)
                class _Shape_Circle(_Shape):
                    radius: int
                _Shape_Circle.__name__ = \"Circle\"
                _Shape_Circle.__qualname__ = _Shape.__qualname__ + \".Circle\"
                _Shape.Circle = _Shape_Circle
            "},
        );
    }

    #[test]
    fn all_unit_with_constant_avoids_enum_form() {
        // python's `Enum` turns every class-body assignment into a *member* —
        // `E.MAX + 5` would crash at runtime while the checker types `MAX` as a
        // constant. an assignment member therefore disqualifies the `Enum`
        // lowering; the sealed hierarchy keeps constants as constants
        check(
            indoc! {"
                enum class E:
                    case A
                    MAX = 10
            "},
            indoc! {"
                from __future__ import annotations
                from typing import ClassVar
                class E:
                    A: ClassVar[_E_A]
                    MAX: int = 10

                class _E_A(E):
                    __slots__ = ()
                    def __repr__(self): return \"A\"
                    def __reduce__(self): return type(self).__qualname__
                _E_A.__name__ = \"A\"
                _E_A.__qualname__ = E.__qualname__ + \".A\"
                E.A = _E_A()
            "},
        );
    }

    #[test]
    fn payload_lowers_to_sealed_hierarchy() {
        check(
            indoc! {"
                enum class Shape:
                    case Circle(radius: int)
                    case Point
            "},
            indoc! {"
                from __future__ import annotations
                from dataclasses import dataclass
                from typing import final, ClassVar
                class Shape:
                    Circle: ClassVar[type[_Shape_Circle]]
                    Point: ClassVar[_Shape_Point]

                @final
                @dataclass(frozen=True, slots=True)
                class _Shape_Circle(Shape):
                    radius: int
                _Shape_Circle.__name__ = \"Circle\"
                _Shape_Circle.__qualname__ = Shape.__qualname__ + \".Circle\"
                Shape.Circle = _Shape_Circle

                class _Shape_Point(Shape):
                    __slots__ = ()
                    def __repr__(self): return \"Point\"
                    def __reduce__(self): return type(self).__qualname__
                _Shape_Point.__name__ = \"Point\"
                _Shape_Point.__qualname__ = Shape.__qualname__ + \".Point\"
                Shape.Point = _Shape_Point()
            "},
        );
    }

    #[test]
    fn named_tuple_variants_with_defaults() {
        // named fields may carry defaults, making them optional at the call
        // site (positionally or as keywords, like any dataclass field)
        check(
            indoc! {"
                enum class Shape:
                    case Rectangle(width: int, height: int)
                    case Polygon(sides: int, closed: bool = True)
            "},
            indoc! {"
                from __future__ import annotations
                from dataclasses import dataclass
                from typing import final, ClassVar
                class Shape:
                    Rectangle: ClassVar[type[_Shape_Rectangle]]
                    Polygon: ClassVar[type[_Shape_Polygon]]

                @final
                @dataclass(frozen=True, slots=True)
                class _Shape_Rectangle(Shape):
                    width: int
                    height: int
                _Shape_Rectangle.__name__ = \"Rectangle\"
                _Shape_Rectangle.__qualname__ = Shape.__qualname__ + \".Rectangle\"
                Shape.Rectangle = _Shape_Rectangle

                @final
                @dataclass(frozen=True, slots=True)
                class _Shape_Polygon(Shape):
                    sides: int
                    closed: bool = True
                _Shape_Polygon.__name__ = \"Polygon\"
                _Shape_Polygon.__qualname__ = Shape.__qualname__ + \".Polygon\"
                Shape.Polygon = _Shape_Polygon
            "},
        );
    }

    #[test]
    fn positional_anonymous_fields_get_synthetic_names() {
        check(
            indoc! {"
                enum class Value:
                    case Pair(int, str)
                    case Nothing
            "},
            indoc! {"
                from __future__ import annotations
                from dataclasses import dataclass
                from typing import final, ClassVar
                class Value:
                    Pair: ClassVar[type[_Value_Pair]]
                    Nothing: ClassVar[_Value_Nothing]

                @final
                @dataclass(frozen=True, slots=True)
                class _Value_Pair(Value):
                    _0: int
                    _1: str
                _Value_Pair.__name__ = \"Pair\"
                _Value_Pair.__qualname__ = Value.__qualname__ + \".Pair\"
                Value.Pair = _Value_Pair

                class _Value_Nothing(Value):
                    __slots__ = ()
                    def __repr__(self): return \"Nothing\"
                    def __reduce__(self): return type(self).__qualname__
                _Value_Nothing.__name__ = \"Nothing\"
                _Value_Nothing.__qualname__ = Value.__qualname__ + \".Nothing\"
                Value.Nothing = _Value_Nothing()
            "},
        );
    }

    #[test]
    fn methods_on_base_are_lowered() {
        // the verbatim-copied method body still flows through the downstream
        // passes: the `float` return annotation becomes `JustFloat`
        check(
            indoc! {"
                enum class Shape:
                    case Circle(radius: int)

                    def area(self) -> float:
                        return 0.0
            "},
            indoc! {"
                from __future__ import annotations
                from ty_extensions import JustFloat
                from dataclasses import dataclass
                from typing import final, ClassVar
                class Shape:
                    Circle: ClassVar[type[_Shape_Circle]]
                    def area(self) -> JustFloat:
                        return 0.0

                @final
                @dataclass(frozen=True, slots=True)
                class _Shape_Circle(Shape):
                    radius: int
                _Shape_Circle.__name__ = \"Circle\"
                _Shape_Circle.__qualname__ = Shape.__qualname__ + \".Circle\"
                Shape.Circle = _Shape_Circle
            "},
        );
    }

    #[test]
    fn unit_enum_keeps_methods() {
        check(
            indoc! {"
                enum class Direction:
                    case North
                    case South

                    def label(self) -> str:
                        return self.name
            "},
            indoc! {"
                from __future__ import annotations
                from enum import Enum, auto
                class Direction(Enum):
                    North = auto()
                    South = auto()
                    def label(self) -> str:
                        return self.name
            "},
        );
    }

    #[test]
    fn payload_variant_omits_slots_below_py310() {
        // `@dataclass(slots=…)` is a 3.10+ option; targeting 3.9 must omit it so
        // the output runs (a frozen dataclass already blocks attribute mutation)
        check_at(
            indoc! {"
                enum class Shape:
                    case Circle(radius: int)
            "},
            PythonVersion::PY39,
            indoc! {"
                from __future__ import annotations
                from dataclasses import dataclass
                from typing import final, ClassVar
                class Shape:
                    Circle: ClassVar[type[_Shape_Circle]]

                @final
                @dataclass(frozen=True)
                class _Shape_Circle(Shape):
                    radius: int
                _Shape_Circle.__name__ = \"Circle\"
                _Shape_Circle.__qualname__ = Shape.__qualname__ + \".Circle\"
                Shape.Circle = _Shape_Circle
            "},
        );
    }

    #[test]
    fn zero_field_payload_variant_gets_pass_body() {
        // `A()` is a no-argument constructor — distinct from the unit
        // value `A` — so it lowers to a fieldless dataclass with a `pass` body
        // (without the body the emitted class would be invalid Python)
        check(
            indoc! {"
                enum class E:
                    case A()
                    case B
            "},
            indoc! {"
                from __future__ import annotations
                from dataclasses import dataclass
                from typing import final, ClassVar
                class E:
                    A: ClassVar[type[_E_A]]
                    B: ClassVar[_E_B]

                @final
                @dataclass(frozen=True, slots=True)
                class _E_A(E):
                    pass
                _E_A.__name__ = \"A\"
                _E_A.__qualname__ = E.__qualname__ + \".A\"
                E.A = _E_A

                class _E_B(E):
                    __slots__ = ()
                    def __repr__(self): return \"B\"
                    def __reduce__(self): return type(self).__qualname__
                _E_B.__name__ = \"B\"
                _E_B.__qualname__ = E.__qualname__ + \".B\"
                E.B = _E_B()
            "},
        );
    }

    #[test]
    fn generic_enum_polyfill_renames_nested_variant_fields() {
        // on the 3.10 polyfill path the enum's type params become module-level
        // `TypeVar`s (`T` → `_T`); the references inside the variant subclass
        // fields must be renamed to match, or they would name an undefined `T`
        check_at(
            indoc! {"
                enum class Result[T, E]:
                    case Ok(T)
                    case Err(E)
            "},
            PythonVersion::PY310,
            indoc! {"
                from __future__ import annotations
                from dataclasses import dataclass
                from typing import final, ClassVar, TypeVar, Generic
                _T = TypeVar(\"_T\")
                _E = TypeVar(\"_E\")
                class Result(Generic[_T, _E]):
                    Ok: ClassVar[type[_Result_Ok]]
                    Err: ClassVar[type[_Result_Err]]

                @final
                @dataclass(frozen=True, slots=True)
                class _Result_Ok(Result):
                    _0: _T
                _Result_Ok.__name__ = \"Ok\"
                _Result_Ok.__qualname__ = Result.__qualname__ + \".Ok\"
                Result.Ok = _Result_Ok

                @final
                @dataclass(frozen=True, slots=True)
                class _Result_Err(Result):
                    _0: _E
                _Result_Err.__name__ = \"Err\"
                _Result_Err.__qualname__ = Result.__qualname__ + \".Err\"
                Result.Err = _Result_Err
            "},
        );
    }

    #[test]
    fn generic_enum_result() {
        check_at(
            indoc! {"
                enum class Result[T, E]:
                    case Ok(T)
                    case Err(E)
            "},
            PythonVersion::PY313,
            indoc! {"
                from __future__ import annotations
                from dataclasses import dataclass
                from typing import final, ClassVar
                class Result[T, E]:
                    Ok: ClassVar[type[_Result_Ok]]
                    Err: ClassVar[type[_Result_Err]]

                @final
                @dataclass(frozen=True, slots=True)
                class _Result_Ok(Result):
                    _0: T
                _Result_Ok.__name__ = \"Ok\"
                _Result_Ok.__qualname__ = Result.__qualname__ + \".Ok\"
                Result.Ok = _Result_Ok

                @final
                @dataclass(frozen=True, slots=True)
                class _Result_Err(Result):
                    _0: E
                _Result_Err.__name__ = \"Err\"
                _Result_Err.__qualname__ = Result.__qualname__ + \".Err\"
                Result.Err = _Result_Err
            "},
        );
    }

    #[test]
    fn generic_recursive_enum_tree() {
        // every variant subclasses the enum (so it inherits methods and is a
        // subtype); the unit variant is a singleton instance, the payload
        // variant a frozen dataclass carrying the type params
        check_at(
            indoc! {"
                enum class Tree[T]:
                    case Leaf
                    case Node(T, Tree[T], Tree[T])
            "},
            PythonVersion::PY313,
            indoc! {"
                from __future__ import annotations
                from dataclasses import dataclass
                from typing import final, ClassVar
                class Tree[T]:
                    Leaf: ClassVar[_Tree_Leaf]
                    Node: ClassVar[type[_Tree_Node]]

                class _Tree_Leaf(Tree):
                    __slots__ = ()
                    def __repr__(self): return \"Leaf\"
                    def __reduce__(self): return type(self).__qualname__
                _Tree_Leaf.__name__ = \"Leaf\"
                _Tree_Leaf.__qualname__ = Tree.__qualname__ + \".Leaf\"
                Tree.Leaf = _Tree_Leaf()

                @final
                @dataclass(frozen=True, slots=True)
                class _Tree_Node(Tree):
                    _0: T
                    _1: Tree[T]
                    _2: Tree[T]
                _Tree_Node.__name__ = \"Node\"
                _Tree_Node.__qualname__ = Tree.__qualname__ + \".Node\"
                Tree.Node = _Tree_Node
            "},
        );
    }

    #[test]
    fn enum_with_no_variants_is_an_error() {
        let err = transpile(
            "enum class Empty:\n    def f(self): ...\n",
            &Config::test_default(),
        )
        .unwrap_err();
        assert!(err.contains("at least one variant"), "got: {err}");
    }

    #[test]
    fn duplicate_variant_name_is_an_error() {
        // variants lower to subclasses attached as `A.Name`, so a within-enum
        // collision would clash rather than miscompile — reject it. (the same
        // name in two *different* enums is fine: `A.Same` vs `B.Same`.)
        let err = transpile(
            "enum class A:\n    case Same(int)\n    case Same(str)\n    case Y\n",
            &Config::test_default(),
        )
        .unwrap_err();
        assert!(err.contains("declared more than once"), "got: {err}");
    }

    #[test]
    fn same_variant_name_across_enums_is_allowed() {
        // variants are qualified (`A.Same`, `B.Same`), so no collision
        transpile(
            "enum class A:\n    case Same(int)\n    case X\nenum class B:\n    case Same(str)\n    case Y\n",
            &Config::test_default(),
        )
        .unwrap();
    }

    #[test]
    fn default_before_required_is_an_error() {
        // a defaulted field before a required one is a dataclass error at import
        // time; surface it as a by-level diagnostic
        let err = transpile(
            "enum class E:\n    case V(a: int = 1, b: int)\n    case Z\n",
            &Config::test_default(),
        )
        .unwrap_err();
        assert!(err.contains("without a default"), "got: {err}");
    }

    /// the enum's body declares each variant. attaching it and resetting its name
    /// happen as the module runs, and so does the `__future__` import that keeps
    /// the annotations naming the variants lazy — a stub never runs
    #[test]
    fn a_stub_declares_variants_without_attaching_them() {
        let out = transpile(
            indoc! {"
                enum class Shape:
                    case Circle(radius: int)
                    case Point
            "},
            &Config {
                is_stub: true,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert_eq!(
            out,
            indoc! {"
                from dataclasses import dataclass
                from typing import final, ClassVar
                class Shape:
                    Circle: ClassVar[type[_Shape_Circle]]
                    Point: ClassVar[_Shape_Point]

                @final
                @dataclass(frozen=True, slots=True)
                class _Shape_Circle(Shape):
                    radius: int

                class _Shape_Point(Shape):
                    __slots__ = ()
                    def __repr__(self): return \"Point\"
                    def __reduce__(self): return type(self).__qualname__
            "}
        );
    }

    /// the lowering binds the variant subclass at module scope, so a module that
    /// already has a class of that name keeps its own and the variant takes another
    #[test]
    fn a_variant_subclass_gives_way_to_a_class_of_that_name() {
        let out = transpile(
            indoc! {"
                class _Shape_Circle:
                    tag = \"mine\"

                enum class Shape:
                    case Circle(radius: int)
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("class _Shape_Circle:\n    tag: str = \"mine\""),
            "the module's own class is gone:\n{out}"
        );
        assert!(
            out.contains("class _Shape_Circle2(Shape):"),
            "the variant did not take another name:\n{out}"
        );
        assert!(
            out.contains("Circle: ClassVar[type[_Shape_Circle2]]"),
            "the declaration names the wrong class:\n{out}"
        );
    }
}
