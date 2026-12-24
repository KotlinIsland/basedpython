//! Rewrites basedpython modifier keywords to Python decorator equivalents.
//!
//! The parser synthesises a `Decorator` node for each modifier keyword — the
//! decorator range covers the keyword text plus trailing whitespace up to but
//! not including the following `class`/`def` token. Because that text starts
//! with a letter rather than `@`, this transform can distinguish synthetic
//! decorators from real ones.
//!
//! Modifier → output mapping
//! ─────────────────────────
//! `final class/def`       → `@final` (from `typing`)
//! `abstract class`        → (modifier deleted, no decorator)
//! `abstract def`          → `@abstractmethod` (from `abc`), and in a class body
//!                           `@_by_abstract` above every decorator
//! `override def`          → `@override` (from `typing`)
//! `open class`            → (modifier deleted, no decorator)
//! `static def`            → `@staticmethod`
//! `class def`             → `@classmethod`
//! `data class`            → `@dataclass(slots=True)` (from `dataclasses`)
//! `frozen data class`     → `@dataclass(frozen=True, slots=True)`
//!                           below 3.10 `slots=True` is the runtime's `@_by_dataclass_slots` instead
//! `let x = 5`             → `x: Final = 5` (from `typing`)
//! `class a = 1`           → `a: ClassVar = 1` (from `typing`)
//! `newtype Foo = int`     → `Foo = NewType("Foo", int)` (from `typing`)
//! `public`                → modifier deleted
//! `private`               → modifier deleted; symbol renamed with `_` prefix
//! `private type X = V`    → `type _X = V` (the modifier is a node flag, not a synthetic decorator)
//! `public type X = V`     → `type X = V`

use ruff_diagnostics::{Edit, Fix};
use ruff_python_ast::helpers::{
    DeclarationMarker, DeclarationMarkerKind, MemberVisibility, declaration_marker_visibility,
    is_classvar_annot_marker_id, is_classvar_marker_id, is_final_marker_id, is_let_marker_id,
};
use ruff_python_ast::helpers::{PROTOCOL_CLASS_MARKER, is_immutable_scalar_default};
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{
    self as ast, Expr, Stmt, StmtAnnAssign, StmtClassDef, StmtFunctionDef, StmtTypeAlias,
};
use ruff_python_stdlib::basedpython::visibility_rename;
use ruff_python_trivia::{SimpleTokenKind, SimpleTokenizer};
use ruff_text_size::{Ranged, TextLen, TextRange, TextSize};
use std::collections::HashMap;
use ty_python_semantic::types::ide_support::SealedListing;

use super::ast_driver::{AstPass, Fragment, PassContext, TextFunction};
use super::qualified_name::QualifiedNames;
use super::repeated_underscore::WrittenNames;
use crate::functions::FunctionRecord;
use crate::type_info::TypeInfo;
use crate::{Config, PythonVersion};

/// basedpython: the visibility a modifier keyword records, read off the
/// synthetic decorator the parser leaves in its place
fn visibility_of(modifier: &str) -> MemberVisibility {
    match modifier {
        "private" => MemberVisibility::Private,
        "protected" => MemberVisibility::Protected,
        _ => MemberVisibility::Public,
    }
}

/// where a class is declared, which decides what a visibility keyword makes of its name
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClassPlace {
    Module,
    ClassBody,
    /// a function's body, where a visibility keyword renames nothing
    Function,
}

/// the name the visibility keyword written on `class` gives it, declared at `place`. `None`
/// when no keyword renames it
pub(crate) fn renamed_class(
    source: &str,
    written: WrittenNames,
    class: &StmtClassDef,
    place: ClassPlace,
) -> Option<String> {
    let keyword =
        class
            .decorator_list
            .iter()
            .find_map(|decorator| match &decorator.expression {
                Expr::Name(name)
                    if matches!(name.id.as_str(), "private" | "protected")
                        && super::source_util::is_synthetic_decorator(source, decorator) =>
                {
                    Some(name.id.as_str())
                }
                _ => None,
            })?;
    match place {
        ClassPlace::Module => Some(written.module_private(class.name.as_str())),
        // a nested class is a member like any other: its visibility is spelled in its name,
        // which for `private` is the `__name` python name-mangles out of subclass scope
        ClassPlace::ClassBody => {
            visibility_rename(class.name.as_str(), visibility_of(keyword).name_prefix())
        }
        ClassPlace::Function => None,
    }
}

/// whether a dataclass field's default is already a field specifier —
/// `field(...)` / `dataclasses.field(...)` — which carries its own factory
fn is_field_specifier(default: &Expr) -> bool {
    let Expr::Call(call) = default else {
        return false;
    };
    match call.func.as_ref() {
        Expr::Name(name) => name.id.as_str() == "field",
        Expr::Attribute(attribute) => attribute.attr.as_str() == "field",
        _ => false,
    }
}

/// whether a member declared with `annotation` is a field to `dataclasses`, which is what may
/// have a default factory. A `ClassVar` is class state and an `InitVar` only a parameter of
/// `__init__`, and a member that lowers to no annotation at all is class state too: `var a = v`
/// is `a = v`, which `dataclasses` does not look at
fn declares_field(annotation: &Expr) -> bool {
    let declared = match DeclarationMarker::of(annotation) {
        Some((marker, declared)) => match marker.kind {
            DeclarationMarkerKind::ClassVar
            | DeclarationMarkerKind::ClassVarAnnot
            | DeclarationMarkerKind::Assign => return false,
            DeclarationMarkerKind::Let
            | DeclarationMarkerKind::Final
            | DeclarationMarkerKind::Annot => declared,
        },
        None => Some(annotation),
    };
    !declared.is_some_and(is_pseudo_field)
}

/// whether a written type is `ClassVar` or `InitVar`, with or without a type argument
fn is_pseudo_field(annotation: &Expr) -> bool {
    let head = match annotation {
        Expr::Subscript(subscript) => subscript.value.as_ref(),
        other => other,
    };
    match head {
        Expr::Name(name) => matches!(name.id.as_str(), "ClassVar" | "InitVar"),
        Expr::Attribute(attribute) => matches!(attribute.attr.as_str(), "ClassVar" | "InitVar"),
        _ => false,
    }
}

#[expect(clippy::struct_excessive_bools)]
pub(crate) struct Modifiers<'src> {
    source: &'src str,
    written: WrittenNames<'src>,
    edits: Vec<Fix>,
    /// the edits of `edits` that write a function's name under the one its visibility gives it
    functions: Vec<TextFunction>,
    /// Needs `from typing import final` (decorator for classes/methods)
    needs_final: bool,
    /// Needs `from typing import Final` (type annotation for constants)
    needs_final_annotation: bool,
    needs_abstractmethod: bool,
    needs_override: bool,
    needs_dataclass: bool,
    /// a mutable field default was rewritten to a `default_factory`
    needs_dataclass_field: bool,
    needs_protocol: bool,
    needs_classvar: bool,
    needs_newtype: bool,
    /// whether a `data class` is given its slots by the runtime helper, on a python whose
    /// `dataclass` has no `slots` option
    slots_by_helper: bool,
    /// whether a `data class` whose methods reach the class through a `__class__` cell is
    /// given its slots by the runtime helper, on a python whose `dataclass(slots=True)`
    /// leaves that cell pointing at the class it replaced
    slots_by_helper_for_class_cell: bool,
    needs_dataclass_slots: bool,
    /// whether an abstract method reads through to an implementation later in the mro,
    /// through the runtime helper. a stub is never run, so it has no use for it
    abstract_by_helper: bool,
    needs_abstract_helper: bool,
    /// what a `protocol` lowers onto
    protocol_base: super::protocol_base::ProtocolBase,
    /// for each class statement that is a member of a `sealed` class, keyed by its range,
    /// the sealed classes it is a member of
    sealed_listings: &'src HashMap<TextRange, SealedListing>,
    /// the name a `newtype` declaration passes `NewType`
    qualified_names: &'src QualifiedNames,
    /// the classes declared `sealed`, in source order
    sealed_classes: Vec<DeclaredClass>,
    /// the members of sealed classes, in source order, each with the names of the sealed
    /// classes it is a member of
    sealed_members: Vec<(DeclaredClass, &'src SealedListing)>,
    /// Tracks the current class-nesting depth so visibility modifiers can
    /// distinguish module-level declarations from class members.
    class_depth: u32,

    /// tracks the current function-nesting depth, so a declaration inside a
    /// function body is not taken for a module-level one
    func_depth: u32,
    /// whether the innermost enclosing scope is a class body — where a
    /// visibility keyword names a member — rather than a function body
    class_body: bool,
}

impl<'src> Modifiers<'src> {
    fn new(
        source: &'src str,
        written: WrittenNames<'src>,
        sealed_listings: &'src HashMap<TextRange, SealedListing>,
        qualified_names: &'src QualifiedNames,
        protocol_base: super::protocol_base::ProtocolBase,
    ) -> Self {
        Self {
            source,
            written,
            edits: Vec::new(),
            functions: Vec::new(),
            needs_final: false,
            needs_final_annotation: false,
            needs_abstractmethod: false,
            needs_override: false,
            needs_dataclass: false,
            needs_dataclass_field: false,
            needs_protocol: false,
            needs_classvar: false,
            needs_newtype: false,
            slots_by_helper: false,
            slots_by_helper_for_class_cell: false,
            needs_dataclass_slots: false,
            abstract_by_helper: false,
            needs_abstract_helper: false,
            protocol_base,
            sealed_listings,
            qualified_names,
            sealed_classes: Vec::new(),
            sealed_members: Vec::new(),
            class_depth: 0,
            func_depth: 0,
            class_body: false,
        }
    }

    /// True when the visitor is directly at module scope — not inside any class
    /// or function body.
    fn at_module_level(&self) -> bool {
        self.class_depth == 0 && self.func_depth == 0
    }

    fn line_indent(&self, pos: TextSize) -> &str {
        super::source_util::line_indent(self.source, pos)
    }

    /// The range an assignment's value occupies, grouping parentheses included.
    /// A modifier lowering replaces everything the statement said ahead of the
    /// value, and an expression's range starts inside its parentheses, so
    /// without this the `(` of a multi-line value is eaten and its `)` stranded
    fn value_range(&self, stmt: &StmtAnnAssign, value: &Expr) -> TextRange {
        // the scan stops at the annotation, which is the last thing written
        // before the value — past it lies only `=`, whitespace, parentheses and
        // comments, and a `#` there is unambiguously one
        let written_before = stmt
            .annotation
            .range()
            .end()
            .max(stmt.target.range().end())
            .max(stmt.range().start());
        super::source_util::parenthesized_value_range(self.source, value.range(), written_before)
    }

    /// the edit that ends a typed declaration's annotation with `close` — `]` for the
    /// `Final[` or `ClassVar[` written around it, nothing in a class body. it reaches only
    /// as far as the `=`, so the `=` and the value stay the source's own: a lowering of the
    /// value (`frozenset[int] = {1}` converting its display) writes from just past the
    /// annotation, and an edit reaching the value would land inside what that one writes.
    /// whitespace before the `=` is kept; parentheses or a comment around the annotation
    /// go, with one space in their place
    fn close_annotation(
        &self,
        annotation_end: TextSize,
        value: TextRange,
        close: &str,
    ) -> Option<Edit> {
        let equals =
            SimpleTokenizer::new(self.source, TextRange::new(annotation_end, value.start()))
                .skip_trivia()
                .find(|token| token.kind() == SimpleTokenKind::Equals);
        let Some(equals) = equals else {
            return Some(Edit::range_replacement(
                format!("{close} = "),
                TextRange::new(annotation_end, value.start()),
            ));
        };
        let between = TextRange::new(annotation_end, equals.start());
        if !self.src(between).chars().all(char::is_whitespace) {
            Some(Edit::range_replacement(format!("{close} "), between))
        } else if close.is_empty() {
            None
        } else {
            Some(Edit::insertion(close.to_owned(), annotation_end))
        }
    }

    fn is_synthetic(&self, dec: &ruff_python_ast::Decorator) -> bool {
        super::source_util::is_synthetic_decorator(self.source, dec)
    }

    /// Return the `id` of the synthetic decorator's Name expression, or `None`
    /// if the decorator is a normal `@…` decorator.
    fn synthetic_name<'a>(&self, dec: &'a ruff_python_ast::Decorator) -> Option<&'a str> {
        if !self.is_synthetic(dec) {
            return None;
        }
        if let Expr::Name(n) = &dec.expression {
            Some(n.id.as_str())
        } else {
            None
        }
    }

    /// `dataclasses` rejects a mutable field default outright — `tags: list[str]
    /// = []` raises `ValueError` when the class body runs — so every non-scalar
    /// default becomes a `default_factory`, re-evaluated per instance.
    ///
    /// This is the same rule [default re-evaluation](super::mutable_defaults)
    /// applies to function parameters, and the same reading: a default written
    /// in the source is written per call, not once.
    fn wrap_mutable_field_defaults(&mut self, class: &StmtClassDef) {
        for stmt in &class.body {
            let Stmt::AnnAssign(field) = stmt else {
                continue;
            };
            let Some(default) = field.value.as_deref() else {
                continue;
            };
            if is_immutable_scalar_default(default) || is_field_specifier(default) {
                continue;
            }
            // class state is shared, not made per instance — `dataclasses` refuses a
            // factory for it, or never calls the one it is given
            if !declares_field(&field.annotation) {
                continue;
            }
            self.needs_dataclass_field = true;
            // two insertions rather than a replacement, so the lowerings written
            // inside the default still apply to it where it now sits
            // the factory is a lambda of the transpiler's own
            let opening = format!(
                "{}(default_factory=",
                self.written.imported("dataclasses", "field")
            );
            let text = format!("{opening}lambda: ");
            self.functions.push(TextFunction {
                range: TextRange::empty(default.range().start()),
                name: opening.len()..opening.len() + "lambda".len(),
                text: text.clone(),
                record: FunctionRecord::Helper,
            });
            self.edits.push(Fix::safe_edit(Edit::insertion(
                text,
                default.range().start(),
            )));
            self.edits.push(Fix::safe_edit(Edit::insertion(
                ")".to_owned(),
                default.range().end(),
            )));
        }
    }

    fn process_class(&mut self, class: &StmtClassDef) {
        // the name the class statement binds once the modifiers below are lowered
        let mut emitted = class.name.as_str().to_owned();
        let mut sealed = false;
        for dec in &class.decorator_list {
            let Some(name) = self.synthetic_name(dec) else {
                continue;
            };
            let indent = self.line_indent(dec.range().start()).to_owned();
            match name {
                "abstract" | "open" => {
                    // Just remove the modifier prefix, no decorator needed.
                    self.edits
                        .push(Fix::safe_edit(Edit::range_deletion(dec.range())));
                }
                "sealed" => {
                    // the class gets its `__sealed_members__` tuple, and each member is
                    // added to it, once every class statement has been seen
                    self.edits
                        .push(Fix::safe_edit(Edit::range_deletion(dec.range())));
                    sealed = true;
                }
                "final" => {
                    self.needs_final = true;
                    self.edits.push(Fix::safe_edit(Edit::range_replacement(
                        format!("@{}\n{indent}", self.written.imported("typing", "final")),
                        dec.range(),
                    )));
                }
                "data_class" | "frozen_data_class" => {
                    self.needs_dataclass = true;
                    let dataclass = self.written.imported("dataclasses", "dataclass");
                    let frozen = name == "frozen_data_class";
                    let decorators = if self.slots_by_helper
                        || (self.slots_by_helper_for_class_cell && reads_class_cell(&class.body))
                    {
                        self.needs_dataclass_slots = true;
                        let options = if frozen { "(frozen=True)" } else { "" };
                        format!(
                            "@{}\n{indent}@{dataclass}{options}\n{indent}",
                            crate::runtime::DATACLASS_SLOTS.name()
                        )
                    } else {
                        let frozen = if frozen { "frozen=True, " } else { "" };
                        format!("@{dataclass}({frozen}slots=True)\n{indent}")
                    };
                    self.edits.push(Fix::safe_edit(Edit::range_replacement(
                        decorators,
                        dec.range(),
                    )));
                    self.wrap_mutable_field_defaults(class);
                }
                PROTOCOL_CLASS_MARKER => {
                    self.needs_protocol = true;
                    // Replace "protocol " with "class "; Protocol base is inserted separately.
                    self.edits.push(Fix::safe_edit(Edit::range_replacement(
                        "class ".to_owned(),
                        dec.range(),
                    )));
                    // a class with type params and no explicit bases has its base
                    // list built by the generics pass (native `[T]` on 3.12+,
                    // `(Generic[_T])` on the legacy path), which adds `Protocol`
                    // there — so the two passes don't emit competing base-parens
                    // around the type params. every other shape keeps the base here
                    if !(class.type_params.is_some() && class.arguments.is_none()) {
                        self.insert_protocol_base(class);
                    }
                }
                "public" => {
                    self.edits
                        .push(Fix::safe_edit(Edit::range_deletion(dec.range())));
                }
                "private" | "protected" => {
                    self.edits
                        .push(Fix::safe_edit(Edit::range_deletion(dec.range())));
                    if self.at_module_level() {
                        if let Some(renamed) =
                            renamed_class(self.source, self.written, class, ClassPlace::Module)
                        {
                            emitted = renamed;
                        }
                        self.rename_with_underscore(class.name.range());
                    } else if self.class_body {
                        if let Some(renamed) =
                            renamed_class(self.source, self.written, class, ClassPlace::ClassBody)
                        {
                            emitted = renamed;
                        }
                        self.rename_with_visibility(&class.name, visibility_of(name));
                    }
                }
                _ => {}
            }
        }
        let declared = || DeclaredClass {
            name: class.name.range(),
            emitted: emitted.clone(),
            statement: class.range(),
        };
        if sealed {
            self.sealed_classes.push(declared());
        }
        if let Some(listing) = self.sealed_listings.get(&class.range()) {
            self.sealed_members.push((declared(), listing));
        }
    }

    fn process_function(&mut self, func: &StmtFunctionDef) {
        for dec in &func.decorator_list {
            let Some(name) = self.synthetic_name(dec) else {
                continue;
            };
            let indent = self.line_indent(dec.range().start()).to_owned();
            match name {
                "abstract" => {
                    self.needs_abstractmethod = true;
                    // `abstractmethod` marks the function it is given, and a class or
                    // static method object refuses the mark, so it goes right above the
                    // `def`, under every other decorator whatever order the modifiers
                    // were written in
                    let abstractmethod = format!(
                        "@{}\n{indent}",
                        self.written.imported("abc", "abstractmethod")
                    );
                    match func.decorator_list.last() {
                        Some(last) if last.range() != dec.range() => {
                            self.edits
                                .push(Fix::safe_edit(Edit::range_deletion(dec.range())));
                            self.edits
                                .push(Fix::safe_edit(Edit::insertion(abstractmethod, last.end())));
                        }
                        _ => self.edits.push(Fix::safe_edit(Edit::range_replacement(
                            abstractmethod,
                            dec.range(),
                        ))),
                    }
                    // the helper wraps whatever the other decorators make of the
                    // method, a property or a class method as much as a function, so
                    // it goes above all of them
                    // a property block's member is written whole by the properties pass,
                    // which places the helper itself
                    let property_block = func.decorator_list.iter().any(|decorator| {
                        matches!(
                            self.synthetic_name(decorator),
                            Some("__property__" | "__static_property__")
                        )
                    });
                    if self.abstract_by_helper && self.class_body && !property_block {
                        self.needs_abstract_helper = true;
                        let first = func
                            .decorator_list
                            .first()
                            .map_or(dec.start(), Ranged::start);
                        self.edits.push(Fix::safe_edit(Edit::insertion(
                            format!(
                                "{}@{}\n",
                                self.line_indent(first),
                                crate::runtime::ABSTRACT.name()
                            ),
                            super::source_util::line_start(self.source, first),
                        )));
                    }
                }
                "final" => {
                    self.needs_final = true;
                    self.edits.push(Fix::safe_edit(Edit::range_replacement(
                        format!("@{}\n{indent}", self.written.imported("typing", "final")),
                        dec.range(),
                    )));
                }
                "override" => {
                    self.needs_override = true;
                    self.edits.push(Fix::safe_edit(Edit::range_replacement(
                        format!("@{}\n{indent}", self.written.imported("typing", "override")),
                        dec.range(),
                    )));
                }
                "open" => {
                    // `open` does not apply to functions; treat as no-op.
                    self.edits
                        .push(Fix::safe_edit(Edit::range_deletion(dec.range())));
                }
                "required" => {
                    // a promise to the checker about the class's subclasses, with
                    // nothing behind it at runtime
                    self.edits
                        .push(Fix::safe_edit(Edit::range_deletion(dec.range())));
                }
                "static" => {
                    self.edits.push(Fix::safe_edit(Edit::range_replacement(
                        format!("@{}\n{indent}", self.written.builtin("staticmethod")),
                        dec.range(),
                    )));
                }
                "classmethod" => {
                    self.edits.push(Fix::safe_edit(Edit::range_replacement(
                        format!("@{}\n{indent}", self.written.builtin("classmethod")),
                        dec.range(),
                    )));
                }
                "public" => {
                    self.edits
                        .push(Fix::safe_edit(Edit::range_deletion(dec.range())));
                }
                "private" | "protected" => {
                    self.edits
                        .push(Fix::safe_edit(Edit::range_deletion(dec.range())));
                    if self.at_module_level() {
                        if let Some(renamed) = self.rename_with_underscore(func.name.range()) {
                            self.record_renamed(func.name.range(), renamed);
                        }
                    } else if self.class_body {
                        // a `private` method is name-mangled to `__name`, a
                        // `protected` one renamed to `_name`. a dunder is left
                        // alone: python calls it by its exact name, so renaming
                        // would change what the method *is* rather than who can
                        // reach it. the one dunder where the keyword says
                        // something, `__init__`, is checked by ty at the
                        // construction site instead
                        let renamed = self.rename_with_visibility(&func.name, visibility_of(name));
                        if let Some(renamed) = renamed {
                            self.record_renamed(func.name.range(), renamed);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// replaces the identifier at `range` with its module-private spelling, which is
    /// answered. `None` for a name already spelled so, which is left as the author wrote it
    fn rename_with_underscore(&mut self, range: TextRange) -> Option<String> {
        let original = self.src(range);
        let renamed = self.written.module_private(original);
        if renamed == original {
            return None;
        }
        self.edits.push(Fix::safe_edit(Edit::range_replacement(
            renamed.clone(),
            range,
        )));
        Some(renamed)
    }

    /// that the edit writing `renamed` over the name of a function at `range` writes the name
    /// the function runs under, for the one the author wrote there
    fn record_renamed(&mut self, range: TextRange, renamed: String) {
        self.functions.push(TextFunction {
            range,
            name: 0..renamed.len(),
            text: renamed,
            record: FunctionRecord::Renamed { name: range },
        });
    }

    /// replaces `name` with the spelling `visibility` gives it, which is answered. `None`, and
    /// no edit, for a name the rename would not hide — see [`visibility_rename`]
    ///
    /// the decision is made on the name the definition *has*, not on the source
    /// the range covers: an `init(…)` shorthand is named `__init__` while its
    /// range covers the `init` keyword, and renaming that would leave the class
    /// with no constructor
    fn rename_with_visibility(
        &mut self,
        name: &ast::Identifier,
        visibility: MemberVisibility,
    ) -> Option<String> {
        let renamed = visibility_rename(name.as_str(), visibility.name_prefix())?;
        self.edits.push(Fix::safe_edit(Edit::range_replacement(
            renamed.clone(),
            name.range(),
        )));
        Some(renamed)
    }

    /// Returns the source text for a range.
    fn src(&self, range: TextRange) -> &str {
        &self.source[usize::from(range.start())..usize::from(range.end())]
    }

    /// `private type X = V` → `type _X = V`, and `public type X = V` → `type X = V`. the
    /// modifier keywords are not synthetic decorators here (a type alias has no decorator
    /// list), they are flags on the node, so the prefix is erased from the source directly. a
    /// module's private alias is renamed, at the definition site and every reference, by the
    /// visibility rename, which reads the module's private symbols
    ///
    /// an alias in a class body is not among them, so it keeps its name
    fn process_type_alias(&mut self, alias: &StmtTypeAlias) {
        if !alias.is_private && !alias.is_public {
            return;
        }
        // the keywords are the alias's first tokens, up to `type`
        let start = alias.range().start();
        let Some(type_keyword) = SimpleTokenizer::starts_at(start, self.source)
            .skip_trivia()
            .find(|token| token.kind() == SimpleTokenKind::Type)
        else {
            return;
        };
        self.edits
            .push(Fix::safe_edit(Edit::range_deletion(TextRange::new(
                start,
                type_keyword.start(),
            ))));
    }

    fn process_ann_assign(&mut self, node: &StmtAnnAssign) {
        // every modifier declaration binds a bare name (`let a: T`), so anything
        // else is a parser-synthesised statement wearing a marker — the
        // `self.<name>: __let__[T] = <name>` an `init(let a: T)` stands for. Those
        // have no source of their own (their ranges point back at the parameter,
        // out of statement order), and the `init_method` pass writes the real
        // lowered line, so there is nothing to rewrite here
        if !node.target.is_name_expr() {
            return;
        }
        let written = self.src(node.target.range()).to_owned();
        // a declaration's visibility is spelled in its name, so every branch
        // below emits the renamed one
        let visibility = declaration_marker_visibility(node.annotation.as_ref());
        let name = if self.class_body {
            visibility_rename(&written, visibility.name_prefix()).unwrap_or(written)
        } else if visibility == MemberVisibility::Private && self.at_module_level() {
            // a module-level `private` variable is renamed the way a module-level
            // `private def` is, and for the same reason. its references are
            // renamed by `visibility_rename`, which asks ty where each one resolves
            self.written.module_private(&written)
        } else {
            written
        };
        // every rewrite below replaces what the statement said ahead of the value,
        // which starts past any decorators written above it — those belong to the
        // decorated-binding lowering, which erases them and wraps the value
        let stmt_start =
            super::source_util::binding_start(self.source, node.range(), &node.decorator_list);

        // `[modifiers] a: T [= v]` where no modifier carries meaning — erase only
        // the modifier prefix; the rest of the statement stays exactly as written,
        // with or without an initializer
        if let Expr::Subscript(s) = node.annotation.as_ref()
            && matches!(s.value.as_ref(), Expr::Name(n) if DeclarationMarker::from_id(n.id.as_str()).is_some_and(|marker| marker.kind == DeclarationMarkerKind::Annot))
        {
            // one edit spanning the prefix *and* the name: a `private` member is
            // emitted under a different name, and a deletion alone would leave
            // the written one behind
            self.edits.push(Fix::safe_edit(Edit::range_replacement(
                name,
                TextRange::new(stmt_start, node.target.range().end()),
            )));
            return;
        }

        let Some(value) = &node.value else {
            // valueless typed `let x: T` / `final x: T` → `x: Final[T]` — a
            // read-only declaration with no initializer, `Final` in every scope
            if let Expr::Subscript(s) = node.annotation.as_ref()
                && matches!(s.value.as_ref(), Expr::Name(n) if is_classvar_annot_marker_id(n.id.as_str()))
            {
                // valueless `class var a: T` → `a: ClassVar[T]`
                let slice = s.slice.as_ref();
                let pre_range = TextRange::new(stmt_start, slice.range().start());
                self.needs_classvar = true;
                self.edits.push(Fix::safe_edit(Edit::range_replacement(
                    format!("{name}: {}[", self.written.imported("typing", "ClassVar")),
                    pre_range,
                )));
                self.edits.push(Fix::safe_edit(Edit::insertion(
                    "]".to_owned(),
                    slice.range().end(),
                )));
            } else if let Expr::Subscript(s) = node.annotation.as_ref()
                && matches!(s.value.as_ref(), Expr::Name(n) if is_let_marker_id(n.id.as_str()) || is_final_marker_id(n.id.as_str()))
            {
                let slice = s.slice.as_ref();
                // start at the statement, not the marker, so any modifier prefix
                // ahead of `let` (e.g. `override let a: T`) is erased too
                let pre_range = TextRange::new(stmt_start, slice.range().start());
                self.needs_final_annotation = true;
                self.edits.push(Fix::safe_edit(Edit::range_replacement(
                    format!("{name}: {}[", self.written.imported("typing", "Final")),
                    pre_range,
                )));
                self.edits.push(Fix::safe_edit(Edit::insertion(
                    "]".to_owned(),
                    slice.range().end(),
                )));
            } else if matches!(node.annotation.as_ref(), Expr::Name(n) if is_let_marker_id(n.id.as_str()) || is_final_marker_id(n.id.as_str()))
            {
                // valueless untyped `let x` / `class let x` → `x: Final` — an
                // uninitialized read-only declaration
                self.needs_final_annotation = true;
                self.edits.push(Fix::safe_edit(Edit::range_replacement(
                    format!("{name}: {}", self.written.imported("typing", "Final")),
                    TextRange::new(stmt_start, node.range().end()),
                )));
            }
            return;
        };

        match node.annotation.as_ref() {
            Expr::Name(ann) => {
                // untyped: `let a = v`, `class let a = v`, `class a = v`, `newtype Foo = v`
                let value_range = self.value_range(node, value);
                let prefix_range = TextRange::new(stmt_start, value_range.start());
                match ann.id.as_str() {
                    id if is_let_marker_id(id) || is_final_marker_id(id) => {
                        self.needs_final_annotation = true;
                        self.edits.push(Fix::safe_edit(Edit::range_replacement(
                            format!("{name}: {} = ", self.written.imported("typing", "Final")),
                            prefix_range,
                        )));
                    }
                    id if DeclarationMarker::from_id(id)
                        .is_some_and(|marker| marker.kind == DeclarationMarkerKind::Assign) =>
                    {
                        // the name and the `=` are two edits, so the type the
                        // inferred-annotation lowering gives a class member lands
                        // between them
                        let target_end = node.target.range().end();
                        self.edits.push(Fix::safe_edit(Edit::range_replacement(
                            name,
                            TextRange::new(stmt_start, target_end),
                        )));
                        self.edits.push(Fix::safe_edit(Edit::range_replacement(
                            " = ".to_owned(),
                            TextRange::new(target_end, value_range.start()),
                        )));
                    }
                    id if is_classvar_marker_id(id) => {
                        self.needs_classvar = true;
                        self.edits.push(Fix::safe_edit(Edit::range_replacement(
                            format!("{name}: {} = ", self.written.imported("typing", "ClassVar")),
                            prefix_range,
                        )));
                    }
                    "__newtype__" => {
                        let value_src = self.src(value_range).to_owned();
                        let name_arg = self.qualified_names.qualify(node.start(), &name);
                        self.needs_newtype = true;
                        self.edits.push(Fix::safe_edit(Edit::range_replacement(
                            format!(
                                "{name} = {}(\"{name_arg}\", {value_src})",
                                self.written.imported("typing", "NewType")
                            ),
                            TextRange::new(stmt_start, value_range.end()),
                        )));
                    }
                    _ => {}
                }
            }
            Expr::Subscript(s) if matches!(s.value.as_ref(), Expr::Name(n) if is_classvar_annot_marker_id(n.id.as_str())) =>
            {
                // `class var a: T [= v]` → `a: ClassVar[T] [= v]`
                let slice = s.slice.as_ref();
                let pre_range = TextRange::new(stmt_start, slice.range().start());
                let close =
                    self.close_annotation(slice.range().end(), self.value_range(node, value), "]");
                self.needs_classvar = true;
                self.edits.push(Fix::safe_edit(Edit::range_replacement(
                    format!("{name}: {}[", self.written.imported("typing", "ClassVar")),
                    pre_range,
                )));
                self.edits.extend(close.map(Fix::safe_edit));
            }
            Expr::Subscript(s) if matches!(s.value.as_ref(), Expr::Name(n) if is_let_marker_id(n.id.as_str()) || is_final_marker_id(n.id.as_str())) =>
            {
                // typed: `let a: T = v` / `final a: T = v` — annotation is
                // Subscript(__let__|__final__, T). callable transform visits only
                // the slice independently, so emit bracket edits around the slice
                // range; they don't overlap with callable's edit
                let is_final =
                    matches!(s.value.as_ref(), Expr::Name(n) if is_final_marker_id(n.id.as_str()));
                let slice = s.slice.as_ref();
                // start at the statement, not the marker, so any modifier prefix
                // ahead of `let` (e.g. `override let a: T = v`) is erased too
                let pre_range = TextRange::new(stmt_start, slice.range().start());
                let value_range = self.value_range(node, value);
                if self.class_depth > 0 && !is_final {
                    // inside class: `a: T = v` (no Final wrapper; keep the type)
                    self.edits.push(Fix::safe_edit(Edit::range_replacement(
                        format!("{name}: "),
                        pre_range,
                    )));
                    let close = self.close_annotation(slice.range().end(), value_range, "");
                    self.edits.extend(close.map(Fix::safe_edit));
                } else {
                    self.needs_final_annotation = true;
                    self.edits.push(Fix::safe_edit(Edit::range_replacement(
                        format!("{name}: {}[", self.written.imported("typing", "Final")),
                        pre_range,
                    )));
                    let close = self.close_annotation(slice.range().end(), value_range, "]");
                    self.edits.extend(close.map(Fix::safe_edit));
                }
            }
            _ => {}
        }
    }

    fn insert_base_class(&mut self, class: &StmtClassDef, base_name: &str) {
        if let Some(args) = &class.arguments {
            // a base is positional, so it goes after the last base and ahead of any keyword:
            // `class P(metaclass=M)` takes it as `class P(Protocol, metaclass=M)`
            if let Some(last) = args.args.last() {
                self.edits.push(Fix::safe_edit(Edit::insertion(
                    format!(", {base_name}"),
                    last.end(),
                )));
            } else if let Some(first) = args.keywords.first() {
                self.edits.push(Fix::safe_edit(Edit::insertion(
                    format!("{base_name}, "),
                    first.start(),
                )));
            } else {
                // right after the `(`, ahead of any comment the empty list holds
                self.edits.push(Fix::safe_edit(Edit::insertion(
                    base_name.to_owned(),
                    args.start() + TextSize::from(1),
                )));
            }
        } else {
            let after_name = class.name.range().end();
            self.edits.push(Fix::safe_edit(Edit::insertion(
                format!("({base_name})"),
                after_name,
            )));
        }
    }

    fn insert_protocol_base(&mut self, class: &StmtClassDef) {
        let protocol = self.protocol_base.name(self.written);
        self.insert_base_class(class, &protocol);
    }
}

impl<'ast> Visitor<'ast> for Modifiers<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        match stmt {
            Stmt::ClassDef(c) => {
                self.process_class(c);
                // Walk the class body with `class_depth` incremented so nested
                // declarations are not treated as module-level for visibility purposes.
                self.class_depth += 1;
                let enclosing = std::mem::replace(&mut self.class_body, true);
                walk_stmt(self, stmt);
                self.class_body = enclosing;
                self.class_depth -= 1;
                return;
            }
            Stmt::FunctionDef(f) => {
                self.process_function(f);
                // walk the body with `func_depth` incremented so declarations in it
                // are not treated as module-level ones
                self.func_depth += 1;
                let enclosing = std::mem::replace(&mut self.class_body, false);
                walk_stmt(self, stmt);
                self.class_body = enclosing;
                self.func_depth -= 1;
                return;
            }
            Stmt::AnnAssign(a) => {
                self.process_ann_assign(a);
            }
            Stmt::TypeAlias(a) => {
                self.process_type_alias(a);
            }
            _ => {}
        }
        walk_stmt(self, stmt);
    }
}

/// a class statement, as the `__sealed_members__` tuples need it
struct DeclaredClass {
    /// the range of the name the class is written with
    name: TextRange,
    /// the name the class statement binds once it is lowered
    emitted: String,
    /// the class statement
    statement: TextRange,
}

/// basedpython: for each class statement of `stmts` that is a member of a `sealed` class, keyed
/// by its range, the sealed classes it is a member of. `stmts` must
/// come from the same parse `types` answers for
pub(crate) fn collect_sealed_listings(
    stmts: &[Stmt],
    types: &dyn TypeInfo,
) -> HashMap<TextRange, SealedListing> {
    struct Collector<'a> {
        types: &'a dyn TypeInfo,
        listings: HashMap<TextRange, SealedListing>,
    }
    impl<'ast> Visitor<'ast> for Collector<'_> {
        fn visit_stmt(&mut self, stmt: &'ast Stmt) {
            if let Stmt::ClassDef(class) = stmt {
                let listing = self.types.sealed_classes_listing(class);
                if !listing.is_empty() {
                    self.listings.insert(class.range(), listing);
                }
            }
            walk_stmt(self, stmt);
        }
    }
    let mut collector = Collector {
        types,
        listings: HashMap::new(),
    };
    collector.visit_body(stmts);
    collector.listings
}

/// The name a module-level `private` symbol is emitted under: one leading
/// underscore, which is python's own mark for "not part of the interface".
///
/// A name that already has one is left alone. Adding a second would make it a
/// `__name`, and python name-mangles every `__name` it reads inside a class
/// body — so `private def _has_room` would become `__has_room` at module level
/// and be looked up as `_Diagnostics__has_room` from a method that calls it.
pub(crate) fn module_private_name(name: &str) -> String {
    if name.starts_with('_') {
        return name.to_owned();
    }
    format!("_{name}")
}

/// whether any function in a class body can reach the class through a `__class__`
/// cell. python gives a class that cell when a function in its body names `super` or
/// `__class__`, so a body naming neither has none. a name anywhere in the body counts,
/// a nested class's included, which can only count a class that has no cell
fn reads_class_cell(body: &[Stmt]) -> bool {
    struct Finder(bool);
    impl<'a> Visitor<'a> for Finder {
        fn visit_expr(&mut self, expr: &'a Expr) {
            if let Expr::Name(name) = expr
                && matches!(name.id.as_str(), "super" | "__class__")
            {
                self.0 = true;
            }
            walk_expr(self, expr);
        }
    }
    let mut finder = Finder(false);
    finder.visit_body(body);
    finder.0
}

pub(crate) struct ModifiersPass<'src> {
    source: &'src str,
    written: WrittenNames<'src>,
    /// see [`collect_sealed_listings`]
    sealed_listings: HashMap<TextRange, SealedListing>,
    qualified_names: &'src QualifiedNames,
    is_stub: bool,
    /// whether the python the module targets has `dataclass(slots=True)`
    dataclass_slots: bool,
    /// whether the `dataclass(slots=True)` of the python the module targets re-points
    /// the `__class__` cell of the class's methods at the class it makes, which 3.13
    /// began doing. before it, zero-argument `super()` in a method raises a `TypeError`
    dataclass_slots_keep_class_cell: bool,
    protocol_base: super::protocol_base::ProtocolBase,
}

impl<'src> ModifiersPass<'src> {
    pub(crate) fn new(
        source: &'src str,
        written: WrittenNames<'src>,
        sealed_listings: HashMap<TextRange, SealedListing>,
        qualified_names: &'src QualifiedNames,
        config: &Config,
    ) -> Self {
        Self {
            source,
            written,
            sealed_listings,
            qualified_names,
            is_stub: config.is_stub,
            dataclass_slots: config.min_version >= PythonVersion::PY310,
            dataclass_slots_keep_class_cell: config.min_version >= PythonVersion::PY313,
            protocol_base: super::protocol_base::ProtocolBase::of(config),
        }
    }
}

impl AstPass for ModifiersPass<'_> {
    fn lowering(&self) -> Option<super::ast_driver::Lowering> {
        Some(super::ast_driver::Lowering::Modifiers)
    }

    /// a declaration whose value a statement expression moves below its suite is re-written
    /// from its `let` prefix, which carries the separator the move normalises
    fn subsumes(&self) -> &'static [super::ast_driver::Lowering] {
        &[super::ast_driver::Lowering::StatementExpression]
    }

    fn run(&self, module: &mut ruff_python_ast::ModModule, ctx: &mut PassContext) {
        let mut inner = Modifiers::new(
            self.source,
            self.written,
            &self.sealed_listings,
            self.qualified_names,
            self.protocol_base,
        );
        // a stub is never run, so it keeps the option a checker reads
        inner.slots_by_helper = !self.dataclass_slots && !self.is_stub;
        inner.slots_by_helper_for_class_cell =
            !self.dataclass_slots_keep_class_cell && !self.is_stub;
        inner.abstract_by_helper = !self.is_stub;
        for stmt in &module.body {
            inner.visit_stmt(stmt);
        }
        let sealed_classes = std::mem::take(&mut inner.sealed_classes);
        let sealed_members = std::mem::take(&mut inner.sealed_members);

        if inner.needs_dataclass_slots {
            ctx.runtime.insert(crate::runtime::DATACLASS_SLOTS);
        }
        if inner.needs_abstract_helper {
            ctx.runtime.insert(crate::runtime::ABSTRACT);
        }
        if inner.needs_protocol
            && let Some(helper) = inner.protocol_base.helper()
        {
            ctx.runtime.insert(helper);
        }
        for (needed, module, name) in [
            (inner.needs_final, "typing", "final"),
            (inner.needs_final_annotation, "typing", "Final"),
            (inner.needs_classvar, "typing", "ClassVar"),
            (inner.needs_newtype, "typing", "NewType"),
            (inner.needs_override, "typing", "override"),
            (inner.needs_abstractmethod, "abc", "abstractmethod"),
            (inner.needs_dataclass, "dataclasses", "dataclass"),
            (inner.needs_dataclass_field, "dataclasses", "field"),
            (
                inner.needs_protocol
                    && inner.protocol_base == super::protocol_base::ProtocolBase::Typing,
                "typing",
                "Protocol",
            ),
        ] {
            if needed {
                ctx.required_imports
                    .push(self.written.import_from(module, &[name]));
            }
        }

        for fix in inner.edits {
            for edit in fix.edits() {
                let range = edit.range();
                let repl = edit.content().unwrap_or_default().to_owned();
                ctx.text_edits.push((range, repl));
            }
        }
        ctx.text_functions.extend(inner.functions);

        // the references to a renamed module-level symbol are rewritten by
        // `visibility_rename`, which asks ty which binding each one resolves to —
        // a parameter or class attribute that shares the name is not the symbol

        // the members tuple is built as the module runs, and a stub never runs. it
        // declares the classes, which is all a checker reads of them
        if !self.is_stub {
            self.add_sealed_members(&sealed_classes, &sealed_members, ctx);
        }
    }
}

impl ModifiersPass<'_> {
    /// give each sealed class its `__sealed_members__` tuple, right after its class
    /// statement, and add each member to the tuple of each sealed class it is a member of,
    /// right after the member's own class statement and in the block it is written in.
    /// ty decides which classes are members, so a base written through an alias counts
    ///
    /// the tuple then holds the members whose statements have run, in the order they ran,
    /// which is what ty types it as: a member declared under an `if` that is not taken, in
    /// a loop, after a `return`, or in a module not yet imported, is in it only once its
    /// statement has run, and code after a member in the same block can read it
    ///
    /// a sealed class bound in the member's own scope is named. one bound anywhere else may
    /// not be nameable there, under an import alias or through an expression, so such a
    /// member has the runtime read the sealed classes off its bases, which covers every one
    /// of them
    fn add_sealed_members(
        &self,
        sealed_classes: &[DeclaredClass],
        sealed_members: &[(DeclaredClass, &SealedListing)],
        ctx: &mut PassContext,
    ) {
        // the lines to insert after each class statement, which for a sealed class that is
        // also a member of another is both its own tuple and its addition to the other's
        let mut inserts: Vec<(TextRange, Vec<String>)> = Vec::new();
        let mut insert = |statement: TextRange, line: String| match inserts
            .iter_mut()
            .find(|(after, _)| *after == statement)
        {
            Some((_, lines)) => lines.push(line),
            None => inserts.push((statement, vec![line])),
        };
        for sealed in sealed_classes {
            insert(
                sealed.statement,
                format!("{}.__sealed_members__ = ()", sealed.emitted),
            );
        }
        for (member, listing) in sealed_members {
            if listing.elsewhere {
                ctx.runtime.insert(crate::runtime::SEALED_MEMBER);
                insert(
                    member.statement,
                    format!("_by_sealed_member({})", member.emitted),
                );
                continue;
            }
            for name in &listing.in_scope {
                let Some(sealed) = sealed_classes.iter().find(|sealed| sealed.name == *name) else {
                    continue;
                };
                insert(
                    member.statement,
                    format!(
                        "{}.__sealed_members__ += ({},)",
                        sealed.emitted, member.emitted
                    ),
                );
            }
        }
        for (statement, lines) in inserts {
            let indent = super::source_util::line_indent(self.source, statement.start());
            let mut text = String::new();
            for line in lines {
                text.push_str(indent);
                text.push_str(&line);
                text.push('\n');
            }
            let end = statement.end().to_usize();
            // at the start of the line after the class statement, so the edit never
            // collides with `empty_declarations`' mid-line `: ...`. without a blank line
            // in between, that is where the next statement starts, so the insert is
            // anchored to the statement boundary: a rewrite of that statement's first
            // expression — a soundness check wrapping it — would otherwise absorb the
            // insert into itself
            match self.source[end..]
                .find('\n')
                .and_then(|newline| TextSize::try_from(end + newline + 1).ok())
            {
                Some(position) => ctx
                    .statement_inserts
                    .push((position, vec![Fragment::Lit(text)])),
                None => ctx.text_edits.push((
                    TextRange::empty(self.source.text_len()),
                    format!("\n{text}"),
                )),
            }
        }
    }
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

    #[test]
    fn final_class() {
        check(
            "final class Foo: ...\n",
            indoc! {"
                from typing import final
                @final
                class Foo: ...
            "},
        );
    }

    #[test]
    fn modifier_chain_with_non_leading_final() {
        // `final` anywhere in a modifier chain must parse — it was missing from
        // the chain-continuation set, so `sealed final class` (final non-leading)
        // panicked the parser. modifiers commute, so both orders match.
        let expected = indoc! {"
            from typing import final
            @final
            class A: ...
            A.__sealed_members__ = ()
            class B(A): ...
            A.__sealed_members__ += (B,)
        "};
        check("sealed final class A\nclass B(A)\n", expected);
        check("final sealed class A\nclass B(A)\n", expected);
    }

    #[test]
    fn final_def() {
        check(
            indoc! {"
                class Base:
                    final def method(self): ...
            "},
            indoc! {"
                from typing import final
                class Base:
                    @final
                    def method(self): ...
            "},
        );
    }

    #[test]
    fn abstract_class() {
        check("abstract class Foo: ...\n", "class Foo: ...\n");
    }

    /// a base goes ahead of the class's keywords, which python takes only after the bases
    #[test]
    fn protocol_base_goes_ahead_of_keywords() {
        check(
            "class M(type): ...\nprotocol P(metaclass=M):\n    x: int\n",
            "from typing import Protocol\nclass M(type): ...\nclass P(Protocol, metaclass=M):\n    x: int\n",
        );
        check(
            "class M(type): ...\nclass A: ...\nprotocol P(A, metaclass=M):\n    x: int\n",
            "from typing import Protocol\nclass M(type): ...\nclass A: ...\nclass P(A, Protocol, metaclass=M):\n    x: int\n",
        );
    }

    /// a `protocol` lowers onto the runtime's base, which refuses an instance of it, unless the
    /// python is written for other tools to read, and a stub always lowers onto `typing`
    #[test]
    fn protocol_lowers_onto_the_runtime_base() {
        let source = indoc! {"
            protocol Sized:
                def size(self) -> int
            protocol Both(Sized):
                def both(self) -> int
        "};
        let out = transpile(
            source,
            &Config {
                compatibility: false,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("class Sized(_ByProtocol):\n")
                && out.contains("class Both(Sized, _ByProtocol):\n")
                && out.contains("class _ByProtocol:\n")
                && !out.contains("import Protocol"),
            "{out}"
        );
        let stub = transpile(
            source,
            &Config {
                compatibility: false,
                is_stub: true,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            stub.contains("class Sized(Protocol):") && !stub.contains("_ByProtocol"),
            "{stub}"
        );
    }

    #[test]
    fn abstract_def() {
        let out = transpile(
            indoc! {"
                class Base:
                    abstract def method(self)
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains(indoc! {"
                class Base:
                    @_by_abstract
                    @abstractmethod
                    def method(self): raise NotImplementedError
            "}) && out.contains("def _by_abstract(member):"),
            "{out}"
        );
    }

    /// `abstractmethod` goes on the function, under `classmethod` and `staticmethod`, which
    /// refuse it, and the helper over everything
    #[test]
    fn abstract_def_under_other_method_modifiers() {
        let out = transpile(
            indoc! {"
                class Base:
                    abstract class def make(cls)
                    static abstract def check()
                    @property
                    abstract def size(self) -> int
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains(indoc! {"
                class Base:
                    @_by_abstract
                    @classmethod
                    @abstractmethod
                    def make(cls): raise NotImplementedError
                    @_by_abstract
                    @staticmethod
                    @abstractmethod
                    def check(): raise NotImplementedError
                    @_by_abstract
                    @property
                    @abstractmethod
                    def size(self) -> int: raise NotImplementedError
            "}),
            "{out}"
        );
    }

    /// a function no class owns has no mro to read through, and a stub is never run
    #[test]
    fn abstract_def_without_the_helper() {
        check(
            "abstract def free()\n",
            "from abc import abstractmethod\n@abstractmethod\ndef free(): raise NotImplementedError\n",
        );
        let out = transpile(
            "class Base:\n    abstract def method(self)\n",
            &Config {
                is_stub: true,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(!out.contains("_by_abstract"), "{out}");
    }

    #[test]
    fn override_def() {
        // Default min_version is PY310; `typing.override` was added in PY312
        // so it must come from `typing_extensions` (typing_redirect handles this).
        check(
            indoc! {"
                class Child:
                    override def method(self): ...
            "},
            indoc! {"
                from typing_extensions import override
                class Child:
                    @override
                    def method(self): ...
            "},
        );
    }

    #[test]
    fn open_class() {
        check("open class Foo: ...\n", "class Foo: ...\n");
    }

    #[test]
    fn static_def() {
        check(
            indoc! {"
                class A:
                    static def helper(): ...
            "},
            indoc! {"
                class A:
                    @staticmethod
                    def helper(): ...
            "},
        );
    }

    /// the class body binds `staticmethod` itself, so the decorator reads the builtin under
    /// a name of its own
    #[test]
    fn static_def_in_a_class_that_binds_staticmethod() {
        check(
            indoc! {"
                class A:
                    staticmethod = 3
                    static def helper(): ...
            "},
            indoc! {"
                from builtins import staticmethod as _staticmethod
                class A:
                    staticmethod: int = 3
                    @_staticmethod
                    def helper(): ...
            "},
        );
    }

    #[test]
    fn class_def() {
        check(
            indoc! {"
                class A:
                    class def from_str(cls, s: str): ...
            "},
            indoc! {"
                class A:
                    @classmethod
                    def from_str(cls, s: str): ...
            "},
        );
    }

    #[test]
    fn data_class() {
        check(
            "data class Point: ...\n",
            indoc! {"
                from dataclasses import dataclass
                @dataclass(slots=True)
                class Point: ...
            "},
        );
    }

    /// `dataclasses` raises `ValueError` for a mutable field default when the
    /// class body runs, so the default has to become a factory — the same
    /// per-use re-evaluation a function parameter's default already gets
    #[test]
    fn a_mutable_field_default_becomes_a_factory() {
        check(
            indoc! {"
                data class Config:
                    tags: list[str] = []
                    opts: dict[str, int] = {}
            "},
            indoc! {"
                from dataclasses import dataclass, field
                @dataclass(slots=True)
                class Config:
                    tags: list[str] = field(default_factory=lambda: [])
                    opts: dict[str, int] = field(default_factory=lambda: {})
            "},
        );
    }

    /// a scalar default is what `dataclasses` accepts as written, an explicit
    /// `field(...)` already carries its own factory, and a `ClassVar` is class
    /// state rather than a field — none of the three is rewritten
    #[test]
    fn only_a_mutable_field_default_is_rewritten() {
        check(
            indoc! {"
                from typing import ClassVar
                from dataclasses import field

                frozen data class Config:
                    name: str = \"x\"
                    count: int = 0
                    explicit: list[int] = field(default_factory=list)
                    registry: ClassVar[list[str]] = []
            "},
            indoc! {"
                from typing import ClassVar
                from dataclasses import field, dataclass

                @dataclass(frozen=True, slots=True)
                class Config:
                    name: str = \"x\"
                    count: int = 0
                    explicit: list[int] = field(default_factory=list)
                    registry: ClassVar[list[str]] = []
            "},
        );
    }

    /// a class variable is not a field however it is declared, and neither is a member that
    /// states no type, which `dataclass` does not see at all
    #[test]
    fn a_data_class_member_that_is_no_field_keeps_its_default() {
        check(
            indoc! {"
                data class Config:
                    class var a: list[int] = []
                    class var b = []
                    class c = []
                    private class var d: list[int] = []
                    protected class e = []
                    var f = []
                    private g = []
                    h: InitVar[list[int]] = []
                    items: list[int] = []
                    let read_only: list[int] = []
            "},
            indoc! {"
                from dataclasses import dataclass, field
                from typing import ClassVar
                @dataclass(slots=True)
                class Config:
                    a: ClassVar[list[int]] = []
                    b: ClassVar = []
                    c: ClassVar = []
                    __d: ClassVar[list[int]] = []
                    _e: ClassVar = []
                    f = []
                    __g = []
                    h: InitVar[list[int]] = []
                    items: list[int] = field(default_factory=lambda: [])
                    read_only: list[int] = field(default_factory=lambda: [])
            "},
        );
    }

    #[test]
    fn frozen_data_class() {
        check(
            "frozen data class Point: ...\n",
            indoc! {"
                from dataclasses import dataclass
                @dataclass(frozen=True, slots=True)
                class Point: ...
            "},
        );
    }

    /// `dataclass` has no `slots` option below 3.10, so the runtime's helper does what it
    /// would, to the class `dataclass` returns
    #[test]
    fn data_class_below_python_310() {
        let out = transpile(
            indoc! {"
                data class Point:
                    x: int

                final frozen data class Frozen:
                    x: int
            "},
            &Config {
                min_version: PythonVersion::PY39,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("@_by_dataclass_slots\n@dataclass\nclass Point:")
                && out.contains(
                    "@final\n@_by_dataclass_slots\n@dataclass(frozen=True)\nclass Frozen:"
                )
                && out.contains("def _by_dataclass_slots(cls):")
                && !out.contains("slots=True"),
            "got:\n{out}"
        );
    }

    /// below 3.13 `dataclass(slots=True)` leaves the `__class__` cell of the class's
    /// methods pointing at the class it replaced, so a class whose methods name `super` or
    /// `__class__` is given its slots by the helper, which re-points the cell
    #[test]
    fn data_class_reaching_its_class_cell_below_python_313() {
        let source = indoc! {"
            class Base:
                def f(self) -> int:
                    return 1

            data class Plain:
                x: int

            data class Calls(Base):
                x: int

                override def f(self) -> int:
                    return super().f() + 1

            frozen data class Names:
                x: int

                def me(self) -> type:
                    return __class__
        "};
        for (target, helper) in [
            (PythonVersion::PY310, true),
            (PythonVersion::PY312, true),
            (PythonVersion::PY313, false),
        ] {
            let out = transpile(
                source,
                &Config {
                    min_version: target,
                    ..Config::test_default()
                },
            )
            .unwrap();
            assert!(
                out.contains("@dataclass(slots=True)\nclass Plain:"),
                "{target}: a class without the cell keeps the option:\n{out}"
            );
            let calls = if helper {
                "@_by_dataclass_slots\n@dataclass\nclass Calls(Base):"
            } else {
                "@dataclass(slots=True)\nclass Calls(Base):"
            };
            let names = if helper {
                "@_by_dataclass_slots\n@dataclass(frozen=True)\nclass Names:"
            } else {
                "@dataclass(frozen=True, slots=True)\nclass Names:"
            };
            assert!(
                out.contains(calls) && out.contains(names),
                "{target}: got:\n{out}"
            );
        }
    }

    #[test]
    fn nested_modifiers_in_class() {
        // Default min_version is PY310; `typing.override` was added in PY312
        // so it must come from `typing_extensions`.
        check(
            indoc! {"
                class Base:
                    override def foo(self): ...
                    static def bar(): ...
                    class def baz(cls): ...
            "},
            indoc! {"
                from typing_extensions import override
                class Base:
                    @override
                    def foo(self): ...
                    @staticmethod
                    def bar(): ...
                    @classmethod
                    def baz(cls): ...
            "},
        );
    }

    #[test]
    fn protocol_class() {
        check(
            "protocol Foo: ...\n",
            indoc! {"
                from typing import Protocol
                class Foo(Protocol): ...
            "},
        );
    }

    #[test]
    fn protocol_with_base() {
        check(
            "protocol Foo(Bar): ...\n",
            indoc! {"
                from typing import Protocol
                class Foo(Bar, Protocol): ...
            "},
        );
    }

    #[test]
    fn private_protocol() {
        // a visibility modifier composes with the `protocol` introducer: both the
        // `private` rename and the `protocol_class` rewrite lower by disjoint edits
        check(
            "private protocol Foo: ...\n",
            indoc! {"
                from typing import Protocol
                class _Foo(Protocol): ...
            "},
        );
    }

    #[test]
    fn private_module_function_already_underscored() {
        // a second underscore would make it a `__name`, which python mangles
        // inside every class body that reads it
        check(
            indoc! {"
                private def _has_room() -> bool:
                    return True
            "},
            indoc! {"
                def _has_room() -> bool:
                    return True
            "},
        );
    }

    #[test]
    fn public_protocol() {
        check(
            "public protocol Foo: ...\n",
            indoc! {"
                from typing import Protocol
                class Foo(Protocol): ...
            "},
        );
    }

    #[test]
    fn let_decl() {
        check(
            "let MAX = 100\n",
            indoc! {"
                from typing import Final
                MAX: Final = 100
            "},
        );
    }

    /// the `Final` a `let` needs joins the module's own `typing` import, which is a line
    /// already there
    #[test]
    fn let_decl_joins_the_module_s_typing_import() {
        check(
            indoc! {"
                from typing import Protocol
                let MAX = 100
            "},
            indoc! {"
                from typing import Protocol, Final
                MAX: Final = 100
            "},
        );
    }

    /// in a session the module's import is an earlier input, which has run, so the `Final`
    /// is imported on a line of its own
    #[test]
    fn let_decl_in_a_session_imports_final_apart() {
        let config = Config {
            session: true,
            ..Config::test_default()
        };
        assert_eq!(
            transpile(
                indoc! {"
                    from typing import Protocol
                    let MAX = 100
                "},
                &config
            )
            .unwrap(),
            crate::python_passthrough::lazify_expected(indoc! {"
                from typing import Final
                from typing import Protocol
                MAX: Final = 100
            "})
        );
    }

    #[test]
    fn class_var_annotated_decl() {
        check(
            indoc! {"
                class A:
                    class var count: int = 0
                    class var kind: str
            "},
            indoc! {"
                from typing import ClassVar
                class A:
                    count: ClassVar[int] = 0
                    kind: ClassVar[str]
            "},
        );
    }

    #[test]
    fn class_let_annotated_decl_is_final() {
        // a read-only class attribute is python's `Final`, which in a class body
        // can be reassigned neither through the class nor an instance
        check(
            indoc! {"
                class A:
                    class let ORIGIN: int = 0
            "},
            indoc! {"
                from typing import Final
                class A:
                    ORIGIN: Final[int] = 0
            "},
        );
    }

    #[test]
    fn class_variable_without_a_type() {
        check(
            indoc! {"
                class A:
                    class let limit = 1
                    class var seen = [1]
                    private class let hidden = 2
                    protected class var total = (
                        1
                        + 2
                    )
            "},
            indoc! {"
                from typing import ClassVar, Final
                class A:
                    limit: Final = 1
                    seen: ClassVar = [1]
                    __hidden: Final = 2
                    _total: ClassVar = (
                        1
                        + 2
                    )
            "},
        );
    }

    #[test]
    fn valueless_class_let_without_a_type() {
        check(
            indoc! {"
                class A:
                    class let a
                    private class let b
            "},
            indoc! {"
                from typing import Final
                class A:
                    a: Final
                    __b: Final
            "},
        );
    }

    #[test]
    fn let_decl_parenthesized_multiline_value() {
        // an expression's range starts inside its parentheses, so the lowering
        // has to reach back out for the `(` or its `)` is stranded below
        check(
            indoc! {"
                let total = (
                    1
                    + 2
                )
            "},
            indoc! {"
                from typing import Final
                total: Final = (
                    1
                    + 2
                )
            "},
        );
    }

    #[test]
    fn typed_let_decl_parenthesized_multiline_value() {
        check(
            indoc! {"
                let total: int = (
                    1
                    + 2
                )
            "},
            indoc! {"
                from typing import Final
                total: Final[int] = (
                    1
                    + 2
                )
            "},
        );
    }

    #[test]
    fn let_decl_parenthesized_value_with_comment() {
        // the walk back to the `(` steps over a trailing comment on the way
        check(
            indoc! {"
                let total = (  # the sum
                    1 + 2
                )
            "},
            indoc! {"
                from typing import Final
                total: Final = (  # the sum
                    1 + 2
                )
            "},
        );
    }

    #[test]
    fn newtype_parenthesized_multiline_value() {
        // `newtype` re-emits the value, so it needs the closing parenthesis too
        check(
            indoc! {"
                newtype Id = (
                    int
                )
            "},
            indoc! {"
                from typing import NewType
                Id = NewType(\"Id\", (
                    int
                ))
            "},
        );
    }

    #[test]
    fn final_var_decl() {
        check("final a = 1", "a = 1");
    }

    #[test]
    fn final_var_decl_in_class() {
        check(
            indoc! {"
                class A:
                    final a = 1
            "},
            indoc! {"
                class A:
                    a: int = 1
            "},
        );
    }

    #[test]
    fn var_decl() {
        // `var` is the mutable counterpart of `let`: the keyword is stripped and
        // nothing is declared beyond the assignment itself — no `Final`
        check("var a = 1\n", "a = 1\n");
    }

    #[test]
    fn var_decl_typed() {
        check("var a: int = 1\n", "a: int = 1\n");
    }

    #[test]
    fn var_decl_valueless_typed() {
        check("var a: int\n", "a: int\n");
    }

    #[test]
    fn var_decl_in_class() {
        check(
            indoc! {"
                class A:
                    var a = 1
                    var b: int = 2
                    var c: str
            "},
            indoc! {"
                class A:
                    a: int = 1
                    b: int = 2
                    c: str
            "},
        );
    }

    #[test]
    fn var_decl_in_function() {
        check(
            indoc! {"
                def f():
                    var a = 1
                    return a
            "},
            indoc! {"
                def f():
                    a = 1
                    return a
            "},
        );
    }

    #[test]
    fn var_decl_with_modifier_chain() {
        // a visibility modifier ahead of `var` is stripped with it, matching the
        // bare-assignment modifier forms
        check("private var a = 1\n", "_a = 1\n");
    }

    #[test]
    fn var_as_identifier_is_not_a_declaration() {
        // as with `let`, `var` only introduces a declaration when shaped like
        // `var NAME =` or `var NAME :` — otherwise it is an ordinary identifier
        check("var = 5\n", "var = 5\n");
        check("var: int = 5\n", "var: int = 5\n");
        check("print(var)\n", "print(var)\n");
        check("var, y = 1, 2\n", "var, y = 1, 2\n");
    }

    #[test]
    fn let_decl_in_class() {
        check(
            indoc! {"
                class A:
                    let foo = 100
            "},
            indoc! {"
                from typing import Final
                class A:
                    foo: Final = 100
            "},
        );
    }

    #[test]
    fn let_decl_valueless_typed() {
        check(
            "let TOP: int\n",
            indoc! {"
                from typing import Final
                TOP: Final[int]
            "},
        );
    }

    #[test]
    fn let_decl_valueless_untyped() {
        // a bare `let x` with neither type nor initializer declares an
        // uninitialized `Final` — a later single assignment binds it
        check(
            "let a\na = 1\n",
            indoc! {"
                from typing import Final
                a: Final
                a = 1
            "},
        );
    }

    #[test]
    fn let_decl_valueless_typed_in_class() {
        // a valueless typed `let` is read-only in every scope, so it keeps the
        // `Final` wrapper inside a class body (unlike the valued form)
        check(
            indoc! {"
                class A:
                    let member: int
            "},
            indoc! {"
                from typing import Final
                class A:
                    member: Final[int]
            "},
        );
    }

    #[test]
    fn let_decl_string() {
        check(
            "let NAME = \"alice\"\n",
            indoc! {"
                from typing import Final
                NAME: Final = \"alice\"
            "},
        );
    }

    #[test]
    fn let_as_identifier_is_not_a_declaration() {
        // `let` only introduces a declaration when shaped like `let NAME =` or
        // `let NAME :`. as a plain identifier it stays untouched (all valid
        // python), and crucially the parser must not panic — a tool such as
        // ERA001 parsing a comment like `# the OS will let us` used to hit a
        // `bump(Equal)` assertion
        check("let = 5\n", "let = 5\n");
        check("let.append(1)\n", "let.append(1)\n");
        check("print(let)\n", "print(let)\n");
    }

    #[test]
    fn class_var_decl() {
        check(
            indoc! {"
                class Foo:
                    class count = 0
            "},
            indoc! {"
                from typing import ClassVar
                class Foo:
                    count: ClassVar = 0
            "},
        );
    }

    #[test]
    fn class_var_multiline_string() {
        check(
            indoc! {r#"
                class A:
                    class x = """
                    asdf
                    asdf
                    """
            "#},
            indoc! {r#"
                from typing import ClassVar
                class A:
                    x: ClassVar = """\
                asdf
                asdf\
                """
            "#},
        );
    }

    #[test]
    fn newtype_decl() {
        check(
            "newtype UserId = int\n",
            indoc! {"
                from typing import NewType
                UserId = NewType(\"UserId\", int)
            "},
        );
    }

    /// pickle finds a class attribute by its path from the module, which a function's locals
    /// have none of
    #[test]
    fn newtype_in_a_class_body_is_named_by_its_classes() {
        check(
            indoc! {"
                class A:
                    newtype N = int
                    class B:
                        newtype M = str
                    def f(self):
                        newtype L = int
            "},
            indoc! {"
                from typing import NewType
                class A:
                    N = NewType(\"A.N\", int)
                    class B:
                        M = NewType(\"A.B.M\", str)
                    def f(self):
                        L = NewType(\"L\", int)
            "},
        );
    }

    #[test]
    fn public_def() {
        check("public def foo(): ...\n", "def foo(): ...\n");
    }

    #[test]
    fn public_class() {
        check("public class Foo: ...\n", "class Foo: ...\n");
    }

    #[test]
    fn private_def() {
        check("private def helper(): ...\n", "def _helper(): ...\n");
    }

    #[test]
    fn a_private_method_of_only_underscores_keeps_its_name() {
        // `__` + `_` is `___`, and python mangles only a name with at most one
        // trailing underscore, so the rename would hide nothing
        check(
            indoc! {"
                class A:
                    private def _(self): ...
            "},
            indoc! {"
                class A:
                    def _(self): ...
            "},
        );
    }

    #[test]
    fn private_def_call_site_renamed() {
        check(
            indoc! {"
                private def helper(): ...

                helper()
            "},
            indoc! {"
                def _helper(): ...

                _helper()
            "},
        );
    }

    #[test]
    fn private_type_alias() {
        check_at(
            "private type Alias = int\n",
            "type _Alias = int\n",
            PythonVersion::PY312,
        );
    }

    #[test]
    fn private_type_alias_references_renamed() {
        check_at(
            indoc! {"
                private type Alias = int | str
                type Pair = tuple[Alias, Alias]

                def f(x: Alias) -> Alias:
                    return x
            "},
            indoc! {"
                type _Alias = int | str
                type Pair = tuple[_Alias, _Alias]

                def f(x: _Alias) -> _Alias:
                    return x
            "},
            PythonVersion::PY312,
        );
    }

    #[test]
    fn private_generic_type_alias() {
        check_at(
            "private type Pair[T] = tuple[T, T]\n",
            "type _Pair[T] = tuple[T, T]\n",
            PythonVersion::PY312,
        );
    }

    #[test]
    fn public_type_alias_untouched() {
        check_at(
            "type Alias = int\n",
            "type Alias = int\n",
            PythonVersion::PY312,
        );
    }

    #[test]
    fn private_type_alias_polyfilled() {
        // below 3.12 the alias lowers to `TypeAliasType`, whose whole-statement
        // replacement subsumes the `private ` deletion and the definition-site
        // rename — both have to come out of the polyfill instead
        check(
            indoc! {"
                private type Alias = int | str
                type Pair = tuple[Alias, Alias]

                def f(x: Alias) -> Alias:
                    return x
            "},
            indoc! {"
                from typing_extensions import TypeAliasType
                _Alias = TypeAliasType(\"_Alias\", int | str)
                Pair = TypeAliasType(\"Pair\", tuple[_Alias, _Alias])

                def f(x: _Alias) -> _Alias:
                    return x
            "},
        );
    }

    #[test]
    fn private_type_alias_already_underscored_polyfilled() {
        check(
            indoc! {"
                private type _Alias = int

                def f(x: _Alias) -> _Alias:
                    return x
            "},
            indoc! {"
                from typing_extensions import TypeAliasType
                _Alias = TypeAliasType(\"_Alias\", int)

                def f(x: _Alias) -> _Alias:
                    return x
            "},
        );
    }

    /// below 3.10 the value's union is spelled `Union[...]`, an edit of the value that the
    /// polyfill's replacement carries along with the `private ` deletion
    #[test]
    fn private_type_alias_with_a_union_polyfilled_below_310() {
        check_at(
            indoc! {"
                private type Alias = int | str

                def f(x: Alias) -> Alias:
                    return x
            "},
            indoc! {"
                from __future__ import annotations
                from typing import Union
                from typing_extensions import TypeAliasType
                _Alias = TypeAliasType(\"_Alias\", Union[int, str])

                def f(x: _Alias) -> _Alias:
                    return x
            "},
            PythonVersion::PY39,
        );
    }

    /// a class body's alias is polyfilled at the class body's indentation, and a
    /// `private` one is a private member there, as it is in the native `type` statement:
    /// declared as `__W`, and read as the mangled `_A__W`
    #[test]
    fn class_body_type_alias_polyfilled() {
        let source = indoc! {"
            class A:
                private type W = int
                type V = list[W]

                def f(self, w: W) -> V:
                    return [w]
        "};
        check_at(
            source,
            indoc! {"
                from typing_extensions import TypeAliasType
                class A:
                    __W = TypeAliasType(\"A.__W\", int)
                    V = TypeAliasType(\"A.V\", list[_A__W])

                    def f(self, w: _A__W) -> V:
                        return [w]
            "},
            PythonVersion::PY310,
        );
        check_at(
            source,
            indoc! {"
                class A:
                    type __W = int
                    type V = list[_A__W]

                    def f(self, w: _A__W) -> V:
                        return [w]
            "},
            PythonVersion::PY312,
        );
    }

    /// `_force_unwrap` is the runtime helper `x!` calls, and `_count` the module's own
    #[test]
    fn a_private_symbol_is_emitted_under_a_name_the_module_does_not_have() {
        let out = transpile(
            indoc! {"
                _count = 0

                private def force_unwrap(x: int) -> int:
                    return x

                private def count() -> int:
                    return force_unwrap(_count)

                def first(x: int | None) -> int:
                    return x!
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("def _force_unwrap2(x: int) -> int:")
                && out.contains("def _count2() -> int:\n    return _force_unwrap2(_count)")
                && out.contains("return _force_unwrap(x)"),
            "got:\n{out}"
        );
    }

    #[test]
    fn private_generic_type_alias_polyfilled() {
        check(
            "private type Pair[T] = tuple[T, T]\n",
            indoc! {"
                from typing import TypeVar
                from typing_extensions import TypeAliasType
                _T = TypeVar(\"_T\")
                _Pair = TypeAliasType(\"_Pair\", tuple[_T, _T], type_params=(_T,))
            "},
        );
    }

    #[test]
    fn override_assign() {
        check("override a = 1\n", "a = 1\n");
    }

    #[test]
    fn final_override_assign() {
        check("final override a = 2\n", "a = 2\n");
    }

    #[test]
    fn arbitrary_modifier_chain_assign() {
        // arbitrary-length chain ahead of `name = value`; transform strips the prefix
        check("final override abstract a = 3\n", "a = 3\n");
    }

    #[test]
    fn override_annotated_assign() {
        // annotated assignment modifiers must parse and strip just like the
        // unannotated form — previously `override x: T` was a parse error while
        // `override x = v` worked
        check("override x: int = 1\n", "x: int = 1\n");
        // `final` in a chain keeps its `Final` qualifier (only the other modifier
        // is stripped); previously it was silently dropped
        check(
            "final override x: int = 1\n",
            "from typing import Final\nx: Final[int] = 1\n",
        );
        check("override x: int\n", "x: int\n");
    }

    #[test]
    fn arbitrary_modifier_chain_def() {
        check(
            "final override abstract def foo(): ...\n",
            indoc! {"
                from abc import abstractmethod
                from typing import final
                from typing_extensions import override
                @final
                @override
                @abstractmethod
                def foo(): ...
            "},
        );
    }

    #[test]
    fn modifier_chain_let_decl() {
        // motivating example: `override final let a = 1`. parses cleanly,
        // resolves to a Final-qualified readonly variable; the modifier
        // prefix is erased by the transform along with the let prefix
        check(
            "override final let a = 1\n",
            indoc! {"
                from typing import Final
                a: Final = 1
            "},
        );
    }

    #[test]
    fn modifier_chain_typed_let_decl_in_class() {
        // `override let a: T = v` inside a class — the modifier prefix ahead of
        // `let` must be erased along with the `let` keyword, leaving a plain
        // annotated attribute. previously `override ` leaked into the output and
        // re-parsing failed
        check(
            indoc! {"
                class B:
                    override let a: int = 2
            "},
            indoc! {"
                class B:
                    a: int = 2
            "},
        );
    }

    #[test]
    fn modifier_chain_typed_let_decl_module_scope() {
        // at module scope the same declaration keeps its `Final[T]` wrapper
        check(
            "override let a: int = 2\n",
            indoc! {"
                from typing import Final
                a: Final[int] = 2
            "},
        );
    }

    #[test]
    fn override_assign_in_class() {
        check(
            indoc! {"
                class Foo:
                    override a = 1
            "},
            indoc! {"
                class Foo:
                    a: int = 1
            "},
        );
    }

    #[test]
    fn abstract_annot() {
        check("abstract a: int\n", "a: int\n");
    }

    #[test]
    fn abstract_annot_in_class() {
        check(
            indoc! {"
                class Foo:
                    abstract a: int
            "},
            indoc! {"
                class Foo:
                    a: int
            "},
        );
    }

    #[test]
    fn private_annot_in_class() {
        // `private` on a class member renames it to the `__name` python
        // name-mangles, whatever else the modifier chain says and whether or not
        // the declaration binds a value
        check(
            indoc! {"
                class Foo:
                    private t: int
                    private var u: int = 1
                    override private v: str = \"v\"
            "},
            indoc! {"
                class Foo:
                    __t: int
                    __u: int = 1
                    __v: str = \"v\"
            "},
        );
    }

    #[test]
    fn abstract_data_class() {
        check(
            "abstract data class A: ...\n",
            indoc! {"
                from dataclasses import dataclass
                @dataclass(slots=True)
                class A: ...
            "},
        );
    }

    #[test]
    fn final_data_class() {
        check(
            "final data class A: ...\n",
            indoc! {"
                from dataclasses import dataclass
                from typing import final
                @final
                @dataclass(slots=True)
                class A: ...
            "},
        );
    }

    #[test]
    fn private_class() {
        check("private class Helper: ...\n", "class _Helper: ...\n");
    }

    #[test]
    fn private_dunder_inside_class() {
        // Inside a class body, `private def`/`private class` renames the
        // symbol with the Python name-mangling prefix `__`, hiding it from
        // subclass scope at runtime
        check(
            indoc! {"
                class Outer:
                    private def helper(self): ...
            "},
            indoc! {"
                class Outer:
                    def __helper(self): ...
            "},
        );
    }

    #[test]
    fn protected_method_inside_class() {
        // `protected` renames with a single underscore, which python does not
        // mangle — a subclass reaches the member under the same name
        check(
            indoc! {"
                class Outer:
                    protected def helper(self): ...
            "},
            indoc! {"
                class Outer:
                    def _helper(self): ...
            "},
        );
    }

    #[test]
    fn a_visibility_keyword_renames_an_attribute() {
        check(
            indoc! {"
                class Outer:
                    private count: int
                    protected step: int = 2
            "},
            indoc! {"
                class Outer:
                    __count: int
                    _step: int = 2
            "},
        );
    }

    #[test]
    fn final_composes_with_a_visibility_keyword() {
        // `final` and the visibility keyword each carry something the other does
        // not — the `Final` qualifier and the rename — so neither is dropped
        check(
            indoc! {"
                class Outer:
                    final private limit: int = 3
            "},
            indoc! {"
                from typing import Final
                class Outer:
                    __limit: Final[int] = 3
            "},
        );
    }

    #[test]
    fn a_visibility_keyword_renames_a_let_binding() {
        check(
            indoc! {"
                class Outer:
                    private let fixed: int = 5
                    protected let bound = 6
            "},
            indoc! {"
                from typing import Final
                class Outer:
                    __fixed: int = 5
                    _bound: Final = 6
            "},
        );
    }

    #[test]
    fn a_visibility_keyword_renames_an_untyped_attribute() {
        // the untyped form binds a member exactly as the annotated one does, so
        // the keyword has to reach it there too
        check(
            indoc! {"
                class Outer:
                    private count = 0
                    protected step = 2
            "},
            indoc! {"
                class Outer:
                    __count: int = 0
                    _step: int = 2
            "},
        );
    }

    #[test]
    fn a_module_level_private_variable_is_renamed() {
        // renamed the way a module-level `private def` is: one leading underscore,
        // python's own mark for "not part of the interface"
        check("private count: int = 1\n", "_count: int = 1\n");
    }

    #[test]
    fn public_method() {
        check(
            indoc! {"
                class Outer:
                    public def helper(self): ...
            "},
            indoc! {"
                class Outer:
                    def helper(self): ...
            "},
        );
    }

    #[test]
    fn sealed_class_members() {
        check(
            indoc! {"
                sealed class A
                class B(A)
                class C(A)
            "},
            indoc! {"
                class A: ...
                A.__sealed_members__ = ()
                class B(A): ...
                A.__sealed_members__ += (B,)
                class C(A): ...
                A.__sealed_members__ += (C,)
            "},
        );
    }

    /// a member in a function body adds itself as its statement runs, and the runtime reads
    /// the sealed class off its bases, so nothing depends on what that body can name
    #[test]
    fn sealed_member_in_a_function_body_adds_itself() {
        let out = transpile(
            indoc! {"
                sealed class A
                def make():
                    class C(A): ...
                class B(A)
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("def make():\n    class C(A): ...\n    _by_sealed_member(C)\n"),
            "{out}"
        );
        assert!(
            out.contains("class B(A): ...\nA.__sealed_members__ += (B,)\n"),
            "{out}"
        );
        assert!(out.contains("def _by_sealed_member(_cls):"), "{out}");
    }

    /// a member of sealed classes in two scopes adds itself to both through the helper alone,
    /// which would otherwise add it to the one in its own scope a second time
    #[test]
    fn sealed_member_of_a_class_in_another_scope_uses_only_the_helper() {
        let out = transpile(
            indoc! {"
                sealed class A
                def make():
                    sealed class B
                    class C(A, B): ...
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("    class C(A, B): ...\n    _by_sealed_member(C)\n"),
            "{out}"
        );
        assert!(!out.contains("__sealed_members__ += (C,)"), "{out}");
    }

    /// with no blank line after a member, it is added to the tuple where the next
    /// statement starts, and a soundness check wrapping that statement's expression
    /// keeps the addition out of the call it opens there
    #[test]
    fn sealed_members_ahead_of_a_checked_statement() {
        let out = transpile(
            indoc! {"
                xs: list[str] = []
                sealed class A
                class B(A)
                xs[0]
            "},
            &Config {
                soundness: crate::SoundnessPositions::defaults(),
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains(indoc! {"
                class B(A): ...
                A.__sealed_members__ += (B,)
                _soundness_check(xs[0], str)
            "}),
            "got:\n{out}"
        );
    }

    #[test]
    fn sealed_class_no_members() {
        check(
            "sealed class A\n",
            indoc! {"
                class A: ...
                A.__sealed_members__ = ()
            "},
        );
    }

    /// a sealed class declared in a function body gets its members tuple in that
    /// body, which is the scope that can name it and its subclasses
    #[test]
    fn sealed_class_in_function_body() {
        check(
            indoc! {"
                def make():
                    sealed class A
                    class B(A)
                    class C(A)
                    return A
            "},
            indoc! {"
                def make():
                    class A: ...
                    A.__sealed_members__ = ()
                    class B(A): ...
                    A.__sealed_members__ += (B,)
                    class C(A): ...
                    A.__sealed_members__ += (C,)
                    return A
            "},
        );
    }

    #[test]
    fn sealed_class_in_class_body() {
        check(
            indoc! {"
                class Outer:
                    sealed class A
                    class B(A)
                print(Outer.A.__sealed_members__)
            "},
            indoc! {"
                class Outer:
                    class A: ...
                    A.__sealed_members__ = ()
                    class B(A): ...
                    A.__sealed_members__ += (B,)
                print(Outer.A.__sealed_members__)
            "},
        );
    }

    /// a class in another scope with the name of a sealed class is not that sealed class, so
    /// its subclasses are not members of anything
    #[test]
    fn sealed_members_follow_the_class_and_not_its_name() {
        let out = transpile(
            indoc! {"
                def make():
                    sealed class A
                    class B(A)
                    return A
                class A
                class D(A)
            "},
            &Config::test_default(),
        )
        .unwrap();
        assert!(
            out.contains("    class B(A): ...\n    A.__sealed_members__ += (B,)\n"),
            "{out}"
        );
        assert!(!out.contains("(D,)"), "{out}");
        assert!(!out.contains("_by_sealed_member"), "{out}");
    }

    /// a member is added in the block its statement is written in, right after it,
    /// so a member whose statement does not run — in a branch not taken, or after a
    /// `return` — is not added, and code after it in the same block can read it
    #[test]
    fn sealed_members_are_added_where_their_statement_runs() {
        check(
            indoc! {"
                sealed class A
                if flag:
                    class B(A)
                else:
                    pass
                for _ in range(2):
                    class C(A)
                def make(flag):
                    sealed class D
                    class E(D)
                    if flag:
                        return D
                    class F(D)
                    return D
            "},
            indoc! {"
                class A: ...
                A.__sealed_members__ = ()
                if flag:
                    class B(A): ...
                    A.__sealed_members__ += (B,)
                else:
                    pass
                for _ in range(2):
                    class C(A): ...
                    A.__sealed_members__ += (C,)
                def make(flag):
                    class D: ...
                    D.__sealed_members__ = ()
                    class E(D): ...
                    D.__sealed_members__ += (E,)
                    if flag:
                        return D
                    class F(D): ...
                    D.__sealed_members__ += (F,)
                    return D
            "},
        );
    }

    /// a member is a class whose base is the sealed class, however the base is
    /// written, as ty decides it
    #[test]
    fn sealed_members_through_another_name() {
        check(
            indoc! {"
                sealed class A
                Base = A
                class B(Base)
            "},
            indoc! {"
                class A: ...
                A.__sealed_members__ = ()
                Base = A
                class B(Base): ...
                A.__sealed_members__ += (B,)
            "},
        );
    }

    /// a sealed class that is a member of another gets a tuple of its own and is
    /// added to the other's
    #[test]
    fn sealed_member_of_a_sealed_class() {
        check(
            indoc! {"
                sealed class A
                sealed class B(A)
            "},
            indoc! {"
                class A: ...
                A.__sealed_members__ = ()
                class B(A): ...
                B.__sealed_members__ = ()
                A.__sealed_members__ += (B,)
            "},
        );
    }

    /// a `private` class is added under the name it is emitted under, which python
    /// mangles in a class body as it does the class statement's own
    #[test]
    fn private_sealed_class() {
        check(
            indoc! {"
                private sealed class A
                private class B(A)
                class Outer:
                    private sealed class X
                    private class Y(X)
            "},
            indoc! {"
                class _A: ...
                _A.__sealed_members__ = ()
                class _B(_A): ...
                _A.__sealed_members__ += (_B,)
                class Outer:
                    class __X: ...
                    __X.__sealed_members__ = ()
                    class __Y(_Outer__X): ...
                    __X.__sealed_members__ += (__Y,)
            "},
        );
    }

    /// the members tuple is assigned as the module runs, and a stub never runs
    #[test]
    fn a_stub_assigns_no_sealed_members() {
        let out = transpile(
            indoc! {"
                sealed class A
                class B(A)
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
                class A: ...
                class B(A): ...
            "}
        );
    }
}
