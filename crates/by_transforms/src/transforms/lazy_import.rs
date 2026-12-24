//! Marks every `import` and `from import` statement as lazy.
//!
//! Two emission strategies, chosen by target Python version:
//!   - **`min_version >= 3.15`** — prepend the `lazy` keyword (PEP 810)
//!   - **`min_version < 3.15`** — rewrite the statement to call a runtime
//!     polyfill. a module import binds `_lazy_module(...)`, a module whose body
//!     runs on first attribute access. a `from` import binds nothing: it
//!     registers its names with the module's `_LazyFrom` (`_lazy_from(...)`),
//!     and every read of one is written as a read through it, which resolves
//!     the name on first use — see [`deferrable_reads`]. The helpers live in
//!     [`crate::runtime`] with the rest of what the emitted python calls
//!
//! An import is deferred where it is written `lazy`, and where it is written neither
//! `lazy` nor `eager` and [`Config::lazy_imports`] is on, which it is unless the project
//! turns it off. An `eager` import never is: the keyword reaches this pass as written,
//! and is dropped here wherever it stands.
//!
//! The reverse direction writes no `eager`: nothing in a python import says whether it has
//! to run where it is written or only binds names, so a python import reverses to a plain
//! one.
//!
//! Both modes skip:
//!   - `from __future__ import ...` — compiler directive
//!   - `from x import *` — `lazy` is not allowed with star imports
//!   - `TYPE_CHECKING` — a flag read statically, whose name may only ever be
//!     bound to `False`
//!
//! The polyfill additionally skips forms it can't safely rewrite:
//!   - a `from` import name whose reads cannot all be rewritten, or which is
//!     read where only the object bound at the import will do
//!   - `import a.b` without an alias (binds the top package, which
//!     `LazyLoader` does not register)
//!   - bootstrap modules (`sys`, `importlib*`) — the helpers depend on them — and
//!     `builtins`, which is loaded before any module runs
//!
//! A multi-name `import a, b` mixing the two is split, keeping a plain import
//! for the names that stay eager.
//!
//! A stub defers nothing — see [`Deferral::Never`].

use ruff_diagnostics::{Edit, Fix};
use ruff_python_ast::helpers::word_token_ranges;
use ruff_python_ast::token::Tokens;
use ruff_python_ast::visitor::source_order::{
    SourceOrderVisitor, walk_interpolated_string_element, walk_t_string,
};
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{Stmt, StmtImport, StmtImportFrom};
use ruff_text_size::{Ranged, TextRange, TextSize};
use std::collections::{HashMap, HashSet};

use super::own_line::statement_separator;
#[cfg(doc)]
use crate::Config;

/// How a module-level import is deferred.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Deferral {
    /// the PEP 810 `lazy` keyword, which python 3.15 and later parse
    Keyword,
    /// a call into the runtime's polyfill, for every target before that
    Polyfill,
    /// not at all. a stub is read by a checker and never executed, so it has
    /// no execution to defer, and what a checker reads off each import is the
    /// binding it makes. every import stays as written, less any `lazy`
    Never,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent lazy-import state flags, not a state machine"
)]
pub(crate) struct LazyImport<'src> {
    source: &'src str,
    tokens: &'src Tokens,
    /// whether the walk is currently in module-level statements. PEP 810's
    /// `lazy` keyword is only valid there
    at_module_level: bool,
    /// modules whose import must stay eager whatever the target version,
    /// because executing them is the point: a module declaring a conformance
    /// registers it at import, so deferring the import defers the conformance
    /// out of existence
    eager: Vec<String>,
    /// bindings that must be made where the import is written: an exception
    /// class, a special form, and a name an annotation or a decorator reads — see
    /// [`ty_python_semantic::SemanticModel::eagerly_imported_names`],
    /// [`annotation_names`] and [`decorator_names`]
    eager_names: Vec<String>,
    deferral: Deferral,
    /// whether an import written neither `lazy` nor `eager` is deferred
    defer_unmarked: bool,
    /// whether a `ty_extensions` import is replaced by runtime bindings, see
    /// [`crate::Config::bind_ty_extensions`]
    bind_ty_extensions: bool,
    pub(crate) edits: Vec<Fix>,
    /// True when at least one statement was rewritten to call
    /// `_lazy_module`; the preamble must define the module helper
    needs_module_helper: bool,
    /// the `from` import names [`deferrable_from_imports`] found every read of, and
    /// whose names may be deferred, by the range of their `ast::Alias`
    ///
    /// [`deferrable_from_imports`]: ty_python_semantic::SemanticModel::deferrable_from_imports
    deferrable: HashSet<TextRange>,
    /// the name the module's `_LazyFrom` is bound under, which every read of a
    /// deferred name is written through
    holder: &'src str,
    /// each name the walk deferred, with the range of the alias that imports it
    pub(crate) deferred: Vec<(TextRange, String)>,
    /// True when at least one `from ty_extensions import X` was rewritten to
    /// a `_TyExtMarker` assignment; the preamble must define the marker
    needs_ty_ext_marker: bool,
    /// an `Intersection` assignment; the preamble must define what it is assigned
    needs_intersection: bool,
    /// a `Top` assignment; the preamble must define what it is assigned
    needs_top: bool,
    /// a `LiteralRange` assignment; the preamble must define what it is assigned
    needs_literal_range: bool,
    /// True when `Character` was imported from `ty_extensions`. unlike the
    /// other type-only names, `Character` is a *concrete* runtime class
    /// (`class Character(str)`) that the grapheme accessors construct, so the
    /// preamble must define the real class rather than the marker
    needs_character_class: bool,
    /// True when `CallSite` was imported from `ty_extensions`: a concrete runtime class too,
    /// which the sites a module's calls are given are made of
    needs_call_site_class: bool,
    /// the names `JustFloat` / `JustComplex` are bound to at runtime: the builtin `float` /
    /// `complex`, under a name of its own where the module binds the builtin's
    builtin_float: String,
    builtin_complex: String,
}

impl<'src> LazyImport<'src> {
    #[expect(
        clippy::too_many_arguments,
        reason = "each is an independent input of the one walk"
    )]
    pub(crate) fn new(
        source: &'src str,
        tokens: &'src Tokens,
        deferral: Deferral,
        defer_unmarked: bool,
        bind_ty_extensions: bool,
        eager: &[String],
        eager_names: &[String],
        deferrable: HashSet<TextRange>,
        holder: &'src str,
        written: super::repeated_underscore::WrittenNames,
    ) -> Self {
        Self {
            builtin_float: written.builtin("float"),
            builtin_complex: written.builtin("complex"),
            source,
            tokens,
            at_module_level: true,
            eager: eager.to_vec(),
            eager_names: eager_names.to_vec(),
            deferral,
            defer_unmarked,
            bind_ty_extensions,
            edits: Vec::new(),
            needs_module_helper: false,
            deferrable,
            holder,
            deferred: Vec::new(),
            needs_ty_ext_marker: false,
            needs_intersection: false,
            needs_top: false,
            needs_literal_range: false,
            needs_character_class: false,
            needs_call_site_class: false,
        }
    }

    /// Strip the leading `lazy` or `eager` keyword of an import, with what separates it from
    /// the `import` or `from` after it, a line continuation too. Called wherever the
    /// statement is left as written
    fn strip_import_keyword(&mut self, stmt_range: TextRange) {
        let mut words = word_token_ranges(self.source, stmt_range);
        if let (Some(keyword), Some(next)) = (words.next(), words.next())
            && matches!(&self.source[keyword], "lazy" | "eager")
        {
            self.edits
                .push(Fix::safe_edit(Edit::range_deletion(TextRange::new(
                    keyword.start(),
                    next.start(),
                ))));
        }
    }

    fn insert_lazy_keyword(&mut self, at: TextSize) {
        self.edits
            .push(Fix::safe_edit(Edit::insertion("lazy ".to_owned(), at)));
    }

    /// a module whose import must stay eager whatever the target version: its
    /// execution is the point of the import, not just the binding
    fn is_eager(&self, name: &str) -> bool {
        self.eager.iter().any(|module| module == name)
    }

    /// a module the polyfill leaves eager. the helpers run on `sys` and `importlib`, and
    /// `builtins` is loaded before any module runs, so deferring it defers nothing — while
    /// a lowering's import of a builtin under a name of its own is one of the imports the
    /// runtime preamble is placed after
    fn is_bootstrap(name: &str) -> bool {
        matches!(name, "sys" | "importlib" | "builtins") || name.starts_with("importlib.")
    }

    /// whether an import runs where it is written: it was written `eager`, or written
    /// neither way where an unmarked import is not deferred
    fn stays_eager(&self, is_eager: bool, is_lazy: bool) -> bool {
        is_eager || (!is_lazy && !self.defer_unmarked)
    }

    fn process_import(&mut self, node: &StmtImport) {
        let stays_eager = self.stays_eager(node.is_eager, node.is_lazy);
        // a stub defers nothing, and a module whose execution is the point of the
        // import is never deferred, whichever mechanism this target uses
        if stays_eager
            || self.deferral == Deferral::Never
            || node
                .names
                .iter()
                .any(|alias| self.is_eager(alias.name.id.as_str()))
        {
            if node.is_lazy || node.is_eager {
                self.strip_import_keyword(node.range());
            }
            return;
        }
        if self.deferral == Deferral::Keyword {
            if !node.is_lazy {
                self.insert_lazy_keyword(node.range().start());
            }
            return;
        }
        let mut lines: Vec<String> = Vec::new();
        // aliases that must stay eager, rendered back as they were written. the
        // rewrite replaces the whole statement, so anything not lazified here
        // has to be re-emitted as a plain import or its name is simply gone
        let mut stays_eager: Vec<String> = Vec::new();
        for alias in &node.names {
            let module = alias.name.id.as_str();
            // `import a.b` without `as` binds `a`, not `a.b`, so `LazyLoader`
            // on `a.b` would never trigger the lazy binding
            let unlazifiable =
                Self::is_bootstrap(module) || (alias.asname.is_none() && module.contains('.'));
            if unlazifiable {
                stays_eager.push(match &alias.asname {
                    Some(a) => format!("{module} as {}", a.id),
                    None => module.to_owned(),
                });
                continue;
            }
            let bind = match &alias.asname {
                Some(a) => a.id.as_str(),
                None => module,
            };
            self.needs_module_helper = true;
            lines.push(format!("{bind} = _lazy_module(\"{module}\")"));
        }
        if lines.is_empty() {
            // Every alias was skipped — strip any `lazy` keyword the parser
            // saw so the output stays valid Python
            if node.is_lazy || node.is_eager {
                self.strip_import_keyword(node.range());
            }
            return;
        }
        if !stays_eager.is_empty() {
            // a statement mixing lazifiable modules with unlazifiable ones is
            // split rather than rewritten wholesale, e.g. `import math, sys`
            // becomes `import sys` plus a `_lazy_module("math")` binding
            lines.insert(0, format!("import {}", stays_eager.join(", ")));
        }
        let separator = statement_separator(self.source, self.tokens, node.start());
        self.edits.push(Fix::safe_edit(Edit::range_replacement(
            lines.join(&separator),
            node.range(),
        )));
    }

    fn process_from(&mut self, node: &StmtImportFrom) {
        let stays_eager = self.stays_eager(node.is_eager, node.is_lazy);
        if self.deferral == Deferral::Never {
            if node.is_lazy || node.is_eager {
                self.strip_import_keyword(node.range());
            }
            return;
        }
        let is_future = node
            .module
            .as_ref()
            .is_some_and(|m| m.id.as_str() == "__future__");
        let is_star = node.names.iter().any(|a| a.name.id.as_str() == "*");
        // `TYPE_CHECKING` is a flag a checker reads statically, not an ordinary
        // binding: deferring it would make each read of it a read through the
        // module's `_LazyFrom`, and a checker only ever accepts the name bound to
        // `False`
        let binds_type_checking = node
            .names
            .iter()
            .any(|a| a.asname.is_none() && a.name.id.as_str() == "TYPE_CHECKING");
        if binds_type_checking {
            if node.is_lazy || node.is_eager {
                self.strip_import_keyword(node.range());
            }
            return;
        }

        // a module whose execution is the point of the import is never deferred
        if node
            .module
            .as_ref()
            .is_some_and(|module| self.is_eager(module.id.as_str()))
        {
            if node.is_lazy || node.is_eager {
                self.strip_import_keyword(node.range());
            }
            return;
        }

        // `ty_extensions` exists only for a checker, so its names are bound to their runtime
        // stand-ins below however the other imports are deferred: a `lazy` import of it fails
        // as soon as anything reads one of them — `typing.get_type_hints` on an annotation
        let is_ty_extensions = node.level == 0
            && node
                .module
                .as_ref()
                .is_some_and(|m| m.id.as_str() == "ty_extensions");
        if is_ty_extensions && !self.bind_ty_extensions {
            if node.is_lazy || node.is_eager {
                self.strip_import_keyword(node.range());
            }
            return;
        }
        if stays_eager && !is_ty_extensions {
            if node.is_eager {
                self.strip_import_keyword(node.range());
            }
            return;
        }
        if self.deferral == Deferral::Keyword && !is_ty_extensions {
            if is_future || is_star {
                if node.is_lazy || node.is_eager {
                    self.strip_import_keyword(node.range());
                }
                return;
            }
            if !node.is_lazy {
                self.insert_lazy_keyword(node.range().start());
            }
            return;
        }

        // Polyfill mode for `from x import y`. Relative imports use
        // `importlib.util.resolve_name(..., __package__)` at runtime
        let polyfill_skip = is_future
            || is_star
            || (node.level == 0
                && node
                    .module
                    .as_ref()
                    .is_some_and(|m| Self::is_bootstrap(m.id.as_str())))
            || (node.level == 0 && node.module.is_none());
        if polyfill_skip {
            if node.is_lazy || node.is_eager {
                self.strip_import_keyword(node.range());
            }
            return;
        }

        let module_part = node.module.as_ref().map(|m| m.id.as_str()).unwrap_or("");
        let dots: String = ".".repeat(node.level as usize);
        let is_relative = node.level > 0;
        // `ty_extensions` is a ty-only module — it has no runtime existence on
        // PyPI. Names imported from it (`Intersection`, `Not`, `TypeOf`,
        // `Top`) are type-only markers. Replace with a stub class that supports
        // `X[T]`, `X | Y`, and use-as-base.
        //
        // `JustFloat` / `JustComplex` are the exception: they mean *just* the
        // builtin (basedpython's int-excluding `float` / `complex`), and that
        // exclusion is static-only — at runtime they are the builtins. Binding
        // them to the marker breaks any consumer that evaluates the annotation
        // at runtime (`get_type_hints`, and so pydantic / dataclasses schema
        // generation), so bind them to the builtin instead
        let is_ty_ext = !is_relative && module_part == "ty_extensions";
        let mut lines: Vec<String> = Vec::new();
        // the names of this statement the pass leaves eager, and the slot in
        // `lines` the one import line they share is written into
        let mut eager_spellings: Vec<String> = Vec::new();
        let mut eager_line: Option<usize> = None;
        // the names this statement registers with the module's `_LazyFrom`, as
        // `(bound, imported)`, and the slot in `lines` the registration goes in
        let mut registered: Vec<(&str, &str)> = Vec::new();
        let mut registration_line: Option<usize> = None;
        // whether the statement imported a bare `Character` or `CallSite` that contributed no
        // binding line — the import must still be *removed* (the preamble class
        // defines it), so force an empty replacement below
        let mut character_only = false;
        for alias in &node.names {
            let name = alias.name.id.as_str();
            let bind = alias.asname.as_ref().map(|a| a.id.as_str()).unwrap_or(name);
            if is_ty_ext {
                // `Character` and `CallSite` are concrete runtime classes, not
                // type-only markers — the preamble defines them. a bare import of
                // one needs no binding line (the class *is* the binding); an
                // aliased one binds the alias to the class
                if name == "Character" || name == "CallSite" {
                    if name == "Character" {
                        self.needs_character_class = true;
                    } else {
                        self.needs_call_site_class = true;
                    }
                    if bind != name {
                        lines.push(format!("{bind} = {name}"));
                    } else {
                        character_only = true;
                    }
                    continue;
                }
                // `JustFloat` / `JustComplex` are type-only aliases whose
                // runtime value is the builtin, so `get_type_hints` (and thus
                // pydantic / dataclasses schema generation) resolves them
                match name {
                    "JustFloat" => lines.push(format!("{bind} = {}", self.builtin_float)),
                    "JustComplex" => lines.push(format!("{bind} = {}", self.builtin_complex)),
                    // a test can be asked about one of these, so it keeps what it is made of
                    "Intersection" => {
                        self.needs_intersection = true;
                        lines.push(format!("{bind} = _ByIntersection"));
                    }
                    "Top" => {
                        self.needs_top = true;
                        lines.push(format!("{bind} = _ByTop"));
                    }
                    // `LiteralRange[0, 3]` evaluates to the range itself, which a type argument
                    // records and `get_type_hints` reads
                    "LiteralRange" => {
                        self.needs_literal_range = true;
                        lines.push(format!("{bind} = _ByLiteralRange"));
                    }
                    _ => {
                        self.needs_ty_ext_marker = true;
                        lines.push(format!("{bind} = _TyExtMarker"));
                    }
                }
                continue;
            }
            let eager = stays_eager || self.eager_names.iter().any(|eager| eager == bind);
            // `from . import x` is no different: `x` is read off the package, and
            // imported as its submodule only when the package has no `x`
            if !eager
                // a name beginning with two underscores could be one the holder's own type
                // answers, `__doc__` among them, and a read of it inside a class body is
                // mangled the moment it is written as an attribute
                && !bind.starts_with("__")
                && self.deferrable.contains(&alias.range())
            {
                if registration_line.is_none() {
                    registration_line = Some(lines.len());
                    lines.push(String::new());
                }
                registered.push((bind, name));
                self.deferred.push((alias.range(), bind.to_owned()));
            } else {
                // re-emit the import as written: the name is read where only the
                // object itself will do, or somewhere a read of it cannot be
                // rewritten
                let spelling = if bind == name {
                    name.to_owned()
                } else {
                    format!("{name} as {bind}")
                };
                // names that shared one import statement go on writing one line
                // between them. the line is held at the position of the first of
                // them, so it keeps its place among the deferred names around it
                if eager_line.is_none() {
                    eager_line = Some(lines.len());
                    lines.push(String::new());
                }
                eager_spellings.push(spelling);
            }
        }
        if let Some(index) = eager_line {
            lines[index] = format!(
                "from {dots}{module_part} import {}",
                eager_spellings.join(", ")
            );
        }
        if let Some(index) = registration_line {
            let names: Vec<String> = registered
                .iter()
                .map(|(bind, name)| format!("\"{bind}\": \"{name}\""))
                .collect();
            let package = if is_relative { ", __package__" } else { "" };
            lines[index] = format!(
                "_lazy_from({}, \"{dots}{module_part}\", {{{}}}{package})",
                self.holder,
                names.join(", ")
            );
        }
        // `character_only` means a bare `Character` or `CallSite` import produced no
        // lines but must still be dropped (the preamble class defines it) so it
        // doesn't survive as a runtime `from ty_extensions import ...`
        if lines.is_empty() {
            if character_only {
                self.edits.push(Fix::safe_edit(Edit::deletion(
                    node.range().start(),
                    node.range().end(),
                )));
            }
            return;
        }
        // one line, padded to the statement's height: everything after the
        // statement keeps the line it had, and the statement can share its line
        // with others, as `if c: from m import x` does
        let height = self.source[node.range()].matches('\n').count();
        self.edits.push(Fix::safe_edit(Edit::range_replacement(
            format!("{}{}", lines.join("; "), "\n".repeat(height)),
            node.range(),
        )));
    }
}

/// every name the annotations python keeps for introspection read, strings included
///
/// whatever reads an annotation back reads its names from the module's namespace —
/// `typing.get_type_hints` evaluates a string annotation against the module's globals, and
/// `dataclasses` tells a `KW_ONLY` pseudo-field apart by asking whether the annotation *is*
/// `dataclasses.KW_ONLY` as the class is made. under the polyfill a deferred `from` import
/// is in that namespace only once something has read it, so a name read here is bound
/// where the import is written
///
/// the annotations are the ones python evaluates, or keeps as a string to evaluate on
/// request: a parameter's and a return's, of a `def` at any depth, and a variable's in a
/// module or class body, a class nested in a function included. a variable annotated
/// inside a function body is never evaluated nor kept, so nothing can read it back. the
/// value of a type alias is not an annotation, and neither is a type parameter's bound:
/// both are ordinary runtime values nothing tells apart by identity
///
/// a string annotation is read as the expression it spells, because `typing.get_type_hints`
/// evaluates it against the module's globals — and under `from __future__ import
/// annotations` every annotation is one, which `dataclasses` resolves the same way. a
/// string that is not an expression names nothing
pub(crate) fn annotation_names(suite: &[Stmt], source: &str) -> Vec<String> {
    struct Names<'src> {
        source: &'src str,
        in_function: bool,
        read: Vec<String>,
    }

    impl Names<'_> {
        fn annotation(&mut self, annotation: &ruff_python_ast::Expr) {
            struct Reads<'n> {
                source: &'n str,
                names: &'n mut Vec<String>,
            }
            impl<'a> Visitor<'a> for Reads<'_> {
                fn visit_expr(&mut self, expr: &'a ruff_python_ast::Expr) {
                    match expr {
                        ruff_python_ast::Expr::Name(name) => {
                            self.names.push(name.id.to_string());
                        }
                        ruff_python_ast::Expr::StringLiteral(string) => {
                            if let Ok(parsed) = ruff_python_parser::typing::parse_type_annotation(
                                string,
                                self.source,
                            ) {
                                self.visit_expr(parsed.expression());
                            }
                        }
                        _ => walk_expr(self, expr),
                    }
                }
            }
            Reads {
                source: self.source,
                names: &mut self.read,
            }
            .visit_expr(annotation);
        }
    }

    impl<'a> Visitor<'a> for Names<'_> {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            match stmt {
                Stmt::FunctionDef(function) => {
                    for parameter in &*function.parameters {
                        if let Some(annotation) = parameter.annotation() {
                            self.annotation(annotation);
                        }
                    }
                    if let Some(returns) = &function.returns {
                        self.annotation(returns);
                    }
                    let outer = std::mem::replace(&mut self.in_function, true);
                    self.visit_body(&function.body);
                    self.in_function = outer;
                }
                Stmt::ClassDef(class) => {
                    let outer = std::mem::replace(&mut self.in_function, false);
                    self.visit_body(&class.body);
                    self.in_function = outer;
                }
                Stmt::AnnAssign(assign) if !self.in_function => {
                    self.annotation(&assign.annotation);
                }
                _ => walk_stmt(self, stmt),
            }
        }

        // an annotation is only ever found on a statement, so no expression needs a look
        fn visit_expr(&mut self, _expr: &'a ruff_python_ast::Expr) {}
    }

    let mut names = Names {
        source,
        in_function: false,
        read: Vec::new(),
    };
    names.visit_body(suite);
    names.read
}

/// every name the type expressions in `quotes` read: the forward references the lowering
/// wrote as strings, each by the text inside its quotes
///
/// python evaluates such a string against the module's namespace whenever something asks for
/// the type, so a name in it is bound where it is imported. the lowering records each quote as
/// it writes it, with whatever lowered inside it lowered, so a name a lowering wrote into one —
/// a hoisted class, a `typing` form — is read as surely as one the source spelled. a string
/// inside the type, a literal's, is a value and names nothing
pub(crate) fn forward_reference_names(quotes: &[String]) -> Vec<String> {
    struct Names(Vec<String>);
    impl<'a> Visitor<'a> for Names {
        fn visit_expr(&mut self, expr: &'a ruff_python_ast::Expr) {
            if let ruff_python_ast::Expr::Name(name) = expr {
                self.0.push(name.id.to_string());
            }
            walk_expr(self, expr);
        }
    }
    let mut names = Names(Vec::new());
    for quote in quotes {
        if let Ok(parsed) = ruff_python_parser::parse_expression(quote) {
            names.visit_expr(parsed.expr());
        }
    }
    names.0
}

/// The names every decorator in `suite` reads, which are bound eagerly.
///
/// A decorator is the other thing read by identity rather than by value. `typing.overload`
/// says the `def` under it is one arm of an overload set — but only while it *is*
/// `typing.overload`; written as a read through the polyfill's `_LazyFrom` it is an unknown
/// callable, and a checker reading the emitted python sees two ordinary functions with `...`
/// bodies instead of the overloads the source declared. The same goes for `final`, `abstractmethod`,
/// `dataclass` and everything else whose whole meaning is which object it is.
///
/// Binding these eagerly costs no laziness at all: a decorator is applied while the module
/// is executing, so a deferred one resolves at import time anyway — the defer buys nothing
/// and loses the declaration
pub(crate) fn decorator_names(suite: &[Stmt]) -> Vec<String> {
    struct Reads<'n> {
        names: &'n mut Vec<String>,
    }

    impl<'a> Visitor<'a> for Reads<'_> {
        fn visit_expr(&mut self, expr: &'a ruff_python_ast::Expr) {
            if let ruff_python_ast::Expr::Name(name) = expr {
                self.names.push(name.id.to_string());
            }
            walk_expr(self, expr);
        }
    }

    struct Names {
        read: Vec<String>,
    }

    impl<'a> Visitor<'a> for Names {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            let decorators = match stmt {
                Stmt::FunctionDef(function) => function.decorator_list.as_slice(),
                Stmt::ClassDef(class) => class.decorator_list.as_slice(),
                _ => &[],
            };
            for decorator in decorators {
                Reads {
                    names: &mut self.read,
                }
                .visit_expr(&decorator.expression);
            }
            walk_stmt(self, stmt);
        }

        // a decorator is only ever found on a statement, so no expression needs a look
        fn visit_expr(&mut self, _expr: &'a ruff_python_ast::Expr) {}
    }

    let mut names = Names { read: Vec::new() };
    names.visit_body(suite);
    names.read
}

/// the aliases whose names the polyfill may defer, each with every read of the name: the
/// imports [`deferrable_from_imports`] found every read of, less those with a read whose source
/// text python keeps — `f"{x=}"` prints the expression as written, and a t-string's
/// `Interpolation` carries it — since a read written through the module's `_LazyFrom` would
/// change that text
///
/// [`deferrable_from_imports`]: ty_python_semantic::SemanticModel::deferrable_from_imports
pub(crate) fn deferrable_reads(
    suite: &[Stmt],
    imports: Vec<ty_python_semantic::DeferrableImport>,
) -> HashMap<TextRange, Vec<TextRange>> {
    #[derive(Default)]
    struct KeptText {
        in_t_string: bool,
        ranges: Vec<TextRange>,
    }

    impl<'a> SourceOrderVisitor<'a> for KeptText {
        fn visit_t_string(&mut self, t_string: &'a ruff_python_ast::TString) {
            let outer = std::mem::replace(&mut self.in_t_string, true);
            walk_t_string(self, t_string);
            self.in_t_string = outer;
        }

        fn visit_interpolated_string_element(
            &mut self,
            element: &'a ruff_python_ast::InterpolatedStringElement,
        ) {
            if let ruff_python_ast::InterpolatedStringElement::Interpolation(interpolation) =
                element
                && (self.in_t_string || interpolation.debug_text.is_some())
            {
                self.ranges.push(interpolation.range());
            }
            // an f-string nested in a t-string's interpolation is part of its text all the same
            walk_interpolated_string_element(self, element);
        }
    }

    let mut kept = KeptText::default();
    kept.visit_body(suite);
    imports
        .into_iter()
        .filter(|import| {
            !import
                .reads
                .iter()
                .any(|read| kept.ranges.iter().any(|range| range.contains_range(*read)))
        })
        .map(|import| (import.alias, import.reads))
        .collect()
}

/// the statements that bind `holder`, the module's `_LazyFrom`, to every name in `names`, and
/// serve those names to other modules through the module's `__getattr__` and `__dir__`
///
/// `globals` is the name the module reads the builtin under
pub(crate) fn holder_lines(holder: &str, names: &[String], globals: &str) -> String {
    let names: Vec<String> = names.iter().map(|name| format!("\"{name}\"")).collect();
    // a one-element tuple needs its comma
    let trailing = if names.len() == 1 { "," } else { "" };
    format!(
        "{holder} = _LazyFrom({globals}(), ({}{trailing}))\n\
         __getattr__ = {holder}.__by_getattr__\n\
         __dir__ = {holder}.__by_dir__\n",
        names.join(", ")
    )
}

/// whether `test` is the `TYPE_CHECKING` flag, spelled bare or through the module it
/// comes from
pub(crate) fn is_type_checking_test(test: &ruff_python_ast::Expr) -> bool {
    match test {
        ruff_python_ast::Expr::Name(name) => name.id.as_str() == "TYPE_CHECKING",
        ruff_python_ast::Expr::Attribute(attr) => attr.attr.as_str() == "TYPE_CHECKING",
        _ => false,
    }
}

impl<'ast> Visitor<'ast> for LazyImport<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        match stmt {
            // PEP 810 allows `lazy` only on a module-level import: inside a
            // function, a class body, or a `try`, it is a syntax error. the
            // polyfill's rewrite is legal anywhere, but it defers module
            // *execution*, which an import written inside a function has
            // usually been placed there to control — so both modes leave a
            // nested import exactly as written
            Stmt::Import(n) if self.at_module_level => self.process_import(n),
            Stmt::ImportFrom(n) if self.at_module_level => self.process_from(n),
            Stmt::Import(n) => {
                if n.is_lazy || n.is_eager {
                    self.strip_import_keyword(n.range());
                }
            }
            Stmt::ImportFrom(n) => {
                if n.is_lazy || n.is_eager {
                    self.strip_import_keyword(n.range());
                }
            }
            _ if ends_deferral(stmt) => {
                let outer = std::mem::replace(&mut self.at_module_level, false);
                walk_stmt(self, stmt);
                self.at_module_level = outer;
            }
            _ => walk_stmt(self, stmt),
        }
    }
}

/// whether no import inside `stmt` is deferred: a function, a class body and a `try`, and
/// an `if TYPE_CHECKING:` body, which never runs, so an import inside it has no execution
/// to defer — and the checker reading the emitted python needs the name it binds for the
/// type expressions that read it
fn ends_deferral(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::FunctionDef(_) | Stmt::ClassDef(_) | Stmt::Try(_) => true,
        Stmt::If(node) => is_type_checking_test(&node.test),
        _ => false,
    }
}

/// The runtime helpers a polyfill-mode lazified module calls, by the name it
/// calls them under. What each of those needs in turn — `_lazy_module`, the
/// `sys` binding — is settled in [`crate::runtime`], off the calls in their own
/// bodies. `needs_from` is whether a `from` import registers names with the module's holder
pub(crate) fn polyfill_helpers(lazy: &LazyImport, needs_from: bool) -> Vec<crate::runtime::Helper> {
    let mut helpers = Vec::new();
    // each only where the emitted code names it, and what those call in turn
    // is the runtime's business
    if lazy.needs_module_helper {
        helpers.push(crate::runtime::LAZY_MODULE);
    }
    if needs_from {
        helpers.push(crate::runtime::LAZY_FROM_HOLDER);
        helpers.push(crate::runtime::LAZY_FROM);
    }
    if lazy.needs_ty_ext_marker {
        helpers.push(crate::runtime::TY_EXT_MARKER);
    }
    if lazy.needs_intersection {
        helpers.push(crate::runtime::INTERSECTION);
    }
    if lazy.needs_top {
        helpers.push(crate::runtime::TOP);
    }
    if lazy.needs_literal_range {
        helpers.push(crate::runtime::LITERAL_RANGE);
    }
    if lazy.needs_character_class {
        helpers.push(crate::runtime::CHARACTER);
    }
    if lazy.needs_call_site_class {
        helpers.push(crate::runtime::CALL_SITE);
    }
    helpers
}

#[cfg(test)]
mod tests {
    use crate::config::PythonVersion;
    use crate::{Config, transpile};
    use indoc::indoc;

    fn cfg_315() -> Config {
        Config {
            min_version: PythonVersion::from((3, 15)),
            ..Config {
                lazy_imports: true,
                bind_ty_extensions: true,
                ..Config::test_default()
            }
        }
    }

    fn check(input: &str, expected: &str) {
        assert_eq!(transpile(input, &cfg_315()).unwrap(), expected);
    }

    #[test]
    fn keyword_simple_import() {
        check("import os\n", "lazy import os\n");
    }

    #[test]
    fn keyword_import_as() {
        check("import os as o\n", "lazy import os as o\n");
    }

    #[test]
    fn keyword_from_import() {
        check("from os import path\n", "lazy from os import path\n");
    }

    #[test]
    fn keyword_future_unchanged() {
        check(
            "from __future__ import annotations\n",
            "from __future__ import annotations\n",
        );
    }

    #[test]
    fn keyword_star_unchanged() {
        check("from os import *\n", "from os import *\n");
    }

    #[test]
    fn keyword_type_checking_unchanged() {
        // a checker only ever accepts the flag bound to `False`
        check(
            "from typing import TYPE_CHECKING\n",
            "from typing import TYPE_CHECKING\n",
        );
    }

    #[test]
    fn keyword_relative_lazified() {
        check("from .pkg import x\n", "lazy from .pkg import x\n");
    }

    #[test]
    fn keyword_existing_passes_through() {
        check("lazy import os\n", "lazy import os\n");
    }

    #[test]
    fn keyword_stripped_on_future() {
        check(
            "lazy from __future__ import annotations\n",
            "from __future__ import annotations\n",
        );
    }

    #[test]
    fn keyword_stripped_on_star() {
        check("lazy from os import *\n", "from os import *\n");
    }

    #[test]
    fn keyword_nested_indent_preserved() {
        check(
            indoc! {"
                if True:
                    import os
            "},
            indoc! {"
                if True:
                    lazy import os
            "},
        );
    }

    // ---- polyfill mode (default config, 3.10) ----

    fn check_polyfill_body(input: &str, expected_body: &str) {
        let out = transpile(
            input,
            &Config {
                lazy_imports: true,
                bind_ty_extensions: true,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("def _lazy_module(") || out.contains("class _LazyFrom:"),
            "missing the polyfill's runtime in:\n{out}"
        );
        assert!(
            out.ends_with(expected_body),
            "expected suffix:\n{expected_body}\n---got---\n{out}"
        );
    }

    #[test]
    fn polyfill_simple_import() {
        check_polyfill_body("import other\n", "other = _lazy_module(\"other\")\n");
    }

    /// every binding stays in the clause, and nothing ahead of the import is written twice
    #[test]
    fn polyfill_import_stays_on_a_line_it_shares() {
        check_polyfill_body(
            indoc! {"
                import sys
                if sys.platform: import math, json
                else: import math, json
                print(1); import math, sys
            "},
            indoc! {r#"
                import sys
                if sys.platform: math = _lazy_module("math"); json = _lazy_module("json")
                else: math = _lazy_module("math"); json = _lazy_module("json")
                print(1); import sys; math = _lazy_module("math")
            "#},
        );
    }

    #[test]
    fn polyfill_import_as() {
        check_polyfill_body("import os as o\n", "o = _lazy_module(\"os\")\n");
    }

    #[test]
    fn polyfill_type_checking_stays_eager() {
        check_polyfill_body(
            "from typing import TYPE_CHECKING\nimport other\n",
            "from typing import TYPE_CHECKING\nother = _lazy_module(\"other\")\n",
        );
    }

    #[test]
    fn polyfill_dotted_with_alias() {
        check_polyfill_body("import os.path as p\n", "p = _lazy_module(\"os.path\")\n");
    }

    #[test]
    fn polyfill_dotted_no_alias_stays_eager() {
        // `import a.b` binds `a` — `LazyLoader` can't register `a` from `a.b`
        let out = transpile(
            "import os.path\n",
            &Config {
                lazy_imports: true,
                bind_ty_extensions: true,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert_eq!(out, "import os.path\n");
    }

    #[test]
    fn polyfill_from_import() {
        check_polyfill_body(
            "from os import path\n",
            "_lazy_from(_by_lazy, \"os\", {\"path\": \"path\"})\n",
        );
    }

    #[test]
    fn polyfill_from_import_multiple() {
        check_polyfill_body(
            "from os import path, getcwd\n",
            "_lazy_from(_by_lazy, \"os\", {\"path\": \"path\", \"getcwd\": \"getcwd\"})\n",
        );
    }

    fn transpile_polyfill(input: &str) -> String {
        transpile(
            input,
            &Config {
                lazy_imports: true,
                bind_ty_extensions: true,
                ..Config::test_default()
            },
        )
        .unwrap()
    }

    #[test]
    fn ty_ext_just_float_binds_to_builtin() {
        // `float` lowers to `JustFloat`; its runtime binding must be the
        // builtin so annotation-introspecting consumers (`get_type_hints`,
        // pydantic / dataclasses schema generation) see a real type, not the
        // opaque `_TyExtMarker`
        let out = transpile_polyfill("a: float\n");
        assert!(
            out.contains("JustFloat = float"),
            "JustFloat should bind to the builtin, got:\n{out}"
        );
        assert!(
            !out.contains("JustFloat = _TyExtMarker"),
            "JustFloat must not bind to the marker, got:\n{out}"
        );
    }

    #[test]
    fn ty_ext_just_complex_binds_to_builtin() {
        let out = transpile_polyfill("a: complex\n");
        assert!(
            out.contains("JustComplex = complex"),
            "JustComplex should bind to the builtin, got:\n{out}"
        );
    }

    /// `ty_extensions` exists only for a checker, so where the other imports are made `lazy`
    /// its names are still bound to their stand-ins: a deferred import of it fails the first
    /// time an annotation naming one is read
    #[test]
    fn ty_ext_names_are_bound_where_imports_are_keyword_lazy() {
        let out = transpile("a: float\nb: not int\n", &cfg_315()).unwrap();
        assert!(
            out.contains("JustFloat = float")
                && out.contains("Not = _TyExtMarker")
                && !out.contains("ty_extensions"),
            "got:\n{out}"
        );
    }

    /// where the module binds `float` itself, `JustFloat` is bound to the builtin, read under
    /// a name of its own
    #[test]
    fn ty_ext_just_float_binds_to_the_builtin_the_module_rebinds() {
        let out = transpile_polyfill("float = int\nfrom ty_extensions import JustFloat\n");
        assert!(
            out.contains("from builtins import float as _float\n")
                && out.contains("JustFloat = _float\n"),
            "got:\n{out}"
        );
    }

    #[test]
    fn ty_ext_other_markers_stay_marker() {
        // a genuinely type-only marker (`Not`, from `not int`) has no runtime
        // meaning, so it keeps the opaque `_TyExtMarker` binding
        let out = transpile_polyfill("a: not int\n");
        assert!(
            out.contains("Not = _TyExtMarker"),
            "non-Just markers should keep the marker binding, got:\n{out}"
        );
    }

    /// `LiteralRange[0, 3]` is a type a value can be tested against and a type argument can
    /// record, so the name is bound to what evaluates it to that range, under whatever name the
    /// module imports it as
    #[test]
    fn ty_ext_literal_range_binds_to_the_range_form() {
        let out = transpile_polyfill(
            "from ty_extensions import LiteralRange, LiteralRange as Rg\na: LiteralRange[0, 3]\n",
        );
        assert!(
            out.contains("LiteralRange = _ByLiteralRange")
                && out.contains("Rg = _ByLiteralRange")
                && out.contains("class _ByLiteralRange")
                && !out.contains("_TyExtMarker"),
            "got:\n{out}"
        );
    }

    #[test]
    fn polyfill_relative_package() {
        check_polyfill_body(
            "from . import x\n",
            "_lazy_from(_by_lazy, \".\", {\"x\": \"x\"}, __package__)\n",
        );
    }

    #[test]
    fn polyfill_relative_attr() {
        check_polyfill_body(
            "from .pkg import x\n",
            "_lazy_from(_by_lazy, \".pkg\", {\"x\": \"x\"}, __package__)\n",
        );
    }

    #[test]
    fn polyfill_relative_double_dot() {
        check_polyfill_body(
            "from .. import x\n",
            "_lazy_from(_by_lazy, \"..\", {\"x\": \"x\"}, __package__)\n",
        );
    }

    #[test]
    fn polyfill_star_unchanged() {
        let out = transpile(
            "from os import *\n",
            &Config {
                lazy_imports: true,
                bind_ty_extensions: true,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert_eq!(out, "from os import *\n");
    }

    #[test]
    fn polyfill_future_unchanged() {
        let out = transpile(
            "from __future__ import annotations\n",
            &Config {
                lazy_imports: true,
                bind_ty_extensions: true,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert_eq!(out, "from __future__ import annotations\n");
    }

    #[test]
    fn polyfill_bootstrap_sys_unchanged() {
        let out = transpile(
            "import sys\n",
            &Config {
                lazy_imports: true,
                bind_ty_extensions: true,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert_eq!(out, "import sys\n");
    }

    /// a builtin read under a name of its own is the builtin itself, which an identity test
    /// against it — the class guard of a literal's type test — needs
    #[test]
    fn polyfill_builtins_import_unchanged() {
        let out = transpile(
            "class str:\n    pass\n\ndef f(a: object) -> bool:\n    return a is \"x\"\n",
            &Config {
                lazy_imports: true,
                bind_ty_extensions: true,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.starts_with("from builtins import str as _str\n")
                && out.contains("return (type(a) is _str and a == \"x\")"),
            "{out}"
        );
    }

    #[test]
    fn polyfill_multi_name_splits_around_bootstrap() {
        // the rewrite replaces the whole statement, so `sys` has to come back
        // as a plain import — dropping it would leave the name unbound
        check_polyfill_body(
            "import math, sys, time\n",
            indoc! {"
                import sys
                math = _lazy_module(\"math\")
                time = _lazy_module(\"time\")
            "},
        );
    }

    #[test]
    fn polyfill_multi_name_splits_around_dotted() {
        check_polyfill_body(
            "import os.path, json\n",
            indoc! {"
                import os.path
                json = _lazy_module(\"json\")
            "},
        );
    }

    #[test]
    fn polyfill_multi_name_keeps_eager_alias() {
        check_polyfill_body(
            "import sys as system, json\n",
            indoc! {"
                import sys as system
                json = _lazy_module(\"json\")
            "},
        );
    }

    #[test]
    fn polyfill_exception_class_stays_eager() {
        // an exception class is bound where it is imported
        let source = indoc! {"
            from json import JSONDecodeError

            def f() -> None:
                try:
                    pass
                except JSONDecodeError:
                    pass
        "};
        // nothing was deferred, so the polyfill's runtime is not emitted at all
        assert_eq!(transpile_polyfill(source), source);
    }

    #[test]
    fn polyfill_exception_class_beside_a_lazy_name() {
        // the statement is split: only the exception has to be bound for real
        let out = transpile_polyfill("from json import JSONDecodeError, dumps\n");
        assert!(
            out.ends_with(
                "from json import JSONDecodeError; _lazy_from(_by_lazy, \"json\", {\"dumps\": \"dumps\"})\n"
            ),
            "got:\n{out}"
        );
    }

    #[test]
    fn polyfill_aliased_exception_class_stays_eager() {
        let out = transpile_polyfill("from json import JSONDecodeError as JDE\n");
        assert!(
            out.ends_with("from json import JSONDecodeError as JDE\n"),
            "got:\n{out}"
        );
    }

    #[test]
    fn polyfill_special_forms_stay_eager() {
        // a special form is recognised by what it *is*: a checker reading the output
        // rejects `ClassVar[int]` once `ClassVar` is anything else, and `dataclasses`
        // tells a bare `ClassVar` or `Final` annotation from a field by identity as the
        // class is made. an ordinary function beside them is still deferred
        let out = transpile_polyfill(indoc! {"
            from typing import ClassVar, Final, Literal, Annotated as Note, cast
        "});
        assert!(
            out.ends_with(
                "from typing import ClassVar, Final, Literal, Annotated as Note; \
                 _lazy_from(_by_lazy, \"typing\", {\"cast\": \"cast\"})\n"
            ),
            "got:\n{out}"
        );
    }

    #[test]
    fn polyfill_special_form_the_lowering_imported_stays_eager() {
        // an enum with payloads lowers to classes whose members are annotated
        // `ClassVar[...]`, and the import of `ClassVar` is the lowering's own — not in
        // the source the transpile started from, so it is the output that is asked
        let out = transpile_polyfill(indoc! {"
            enum class Shape:
                case Circle(radius: int)
                case Empty
        "});
        assert!(
            out.contains("ClassVar[type[_Shape_Circle]]"),
            "the enum no longer lowers through ClassVar, got:\n{out}"
        );
        assert!(
            !out.contains("\"ClassVar\": "),
            "a special form was deferred, got:\n{out}"
        );
        assert!(
            out.contains("from typing import final, ClassVar\n"),
            "got:\n{out}"
        );
    }

    #[test]
    fn polyfill_names_an_annotation_reads_stay_eager() {
        // `dataclasses` tells a `KW_ONLY` annotation from a field by identity, and a
        // type hint read back is compared by identity, so a name any annotation reads is
        // bound to the real object. the decorator beside them is read by identity too —
        // see `polyfill_a_decorator_stays_eager`
        let out = transpile_polyfill(indoc! {"
            from dataclasses import dataclass, KW_ONLY, InitVar
            from fractions import Fraction

            @dataclass
            class Row:
                name: str
                _: KW_ONLY
                seed: InitVar[int] = 0

            def half(value: Fraction) -> None:
                pass
        "});
        assert!(
            out.contains(indoc! {"
                from dataclasses import dataclass, KW_ONLY, InitVar
                from fractions import Fraction
            "}),
            "got:\n{out}"
        );
    }

    /// and the same rule is what keeps a `decorator def`'s own declaration readable: the
    /// `overload` it imports is the whole reason the two stubs it emits are an overload set.
    /// deferred, a checker read them as two ordinary functions and reported `empty-body` on
    /// each, plus `invalid-parameter-default` on the `= ...` an overload stub writes
    #[test]
    fn polyfill_the_overload_a_decorator_def_imports_stays_eager() {
        let out = transpile_polyfill(indoc! {"
            decorator def d(fn: (...) -> object) -> int:
                return 1
        "});
        assert!(
            out.contains("from typing import Callable, overload\n"),
            "got:\n{out}"
        );
        assert!(
            !out.contains("\"overload\": "),
            "the overload declaration was deferred, got:\n{out}"
        );
    }

    /// a decorator says what the definition under it *is*, and it says so by identity.
    /// deferred, `@dataclass` is a read a checker reading the emitted python cannot
    /// recognize: it read `Row` as an ordinary class and reported `Row("x")` as too many
    /// positional arguments, where the source declares a one-field dataclass. deferring one
    /// buys nothing either — a decorator is applied while the module executes, so a
    /// deferred one resolves at import time regardless
    #[test]
    fn polyfill_a_decorator_stays_eager() {
        let out = transpile_polyfill(indoc! {"
            from functools import cache, reduce

            @cache
            def f() -> int:
                return reduce(lambda a, b: a + b, [1, 2], 0)
        "});
        assert!(out.contains("from functools import cache; "), "got:\n{out}");
        assert!(
            out.contains("_lazy_from(_by_lazy, \"functools\", {\"reduce\": \"reduce\"})")
                && out.contains("return _by_lazy.reduce("),
            "a name only called stopped being deferred, got:\n{out}"
        );
    }

    #[test]
    fn polyfill_a_name_read_at_runtime_and_in_an_annotation_stays_eager() {
        let out = transpile_polyfill(indoc! {"
            from fractions import Fraction

            def half(value: Fraction) -> Fraction:
                return value / Fraction(2)
        "});
        assert!(
            out.starts_with("from fractions import Fraction\n"),
            "got:\n{out}"
        );
    }

    #[test]
    fn polyfill_a_name_an_annotation_the_lowering_wrote_reads_stays_eager() {
        // a class-body assignment is given the annotation its value's type spells, so the
        // source reads `Fraction` only at runtime and the output reads it in an annotation
        let out = transpile_polyfill(indoc! {"
            from fractions import Fraction

            class Price:
                amount = Fraction(1, 2)
        "});
        assert!(
            out.contains("amount: Fraction = Fraction(1, 2)"),
            "the class-body assignment is no longer annotated, got:\n{out}"
        );
        assert!(
            out.starts_with("from fractions import Fraction\n"),
            "got:\n{out}"
        );
    }

    #[test]
    fn polyfill_a_name_only_read_at_runtime_stays_deferred() {
        check_polyfill_body(
            indoc! {"
                from json import dumps

                def show(value: int) -> str:
                    return dumps(value)
            "},
            indoc! {"
                _lazy_from(_by_lazy, \"json\", {\"dumps\": \"dumps\"})

                def show(value: int) -> str:
                    return _by_lazy.dumps(value)
            "},
        );
    }

    #[test]
    fn polyfill_a_name_only_a_local_variable_annotation_reads_stays_deferred() {
        // a local variable's annotation is never evaluated, and nothing can read it back
        let out = transpile_polyfill(indoc! {"
            from fractions import Fraction

            def half() -> None:
                value: Fraction = 1
        "});
        assert!(
            out.contains("_lazy_from(_by_lazy, \"fractions\", {\"Fraction\": \"Fraction\"})"),
            "got:\n{out}"
        );
    }

    #[test]
    fn polyfill_an_annotation_under_future_annotations_stays_eager() {
        // every annotation is a string at runtime, and `typing.get_type_hints` evaluates
        // it against the module's globals, where a deferred name is not until it is read
        let out = transpile_polyfill(indoc! {"
            from __future__ import annotations
            from fractions import Fraction

            def half(value: Fraction) -> None:
                pass
        "});
        assert!(
            out.contains("from fractions import Fraction\n"),
            "got:\n{out}"
        );
    }

    fn assert_eager(source: &str, out: &str) {
        assert!(
            out.contains("from json import dumps") && !out.contains("_by_lazy"),
            "the import was deferred:\n{source}\n---got---\n{out}"
        );
    }

    /// a read reaches the module's binding from any scope that does not bind the name
    /// itself, and each one is written through the module's `_LazyFrom`
    #[test]
    fn polyfill_every_read_of_a_deferred_name_is_written_through_the_holder() {
        let out = transpile_polyfill(indoc! {r#"
            from json import dumps

            def nested() -> object:
                def inner() -> object:
                    return dumps
                return inner()

            class Body:
                value = dumps

            def default(f: object = dumps) -> object:
                return f

            def reads_global() -> object:
                global dumps
                return dumps

            later = lambda: dumps
            listed = [dumps for _ in range(1)]
            text = f"{dumps!r:>4}"
        "#});
        for read in [
            "return _by_lazy.dumps\n",
            "value = _by_lazy.dumps\n",
            // a default is evaluated per call in `.by`, so it is read in the function
            "f = _by_lazy.dumps\n",
            "lambda: _by_lazy.dumps\n",
            "[_by_lazy.dumps for _ in range(1)]",
            "f\"{_by_lazy.dumps!r:>4}\"",
        ] {
            assert!(out.contains(read), "missing `{read}` in:\n{out}");
        }
        assert_eq!(out.matches("_by_lazy.dumps").count(), 7, "{out}");
    }

    /// anything else that binds the name, anywhere in the module, leaves a read that may find
    /// either binding, so the import is left as it was written
    #[test]
    fn polyfill_a_name_bound_again_stays_eager() {
        for rebinding in [
            "dumps = 5",
            "dumps += 1",
            "dumps: int = 1",
            "def dumps() -> None:\n    pass",
            "class dumps:\n    pass",
            "for dumps in range(1):\n    pass",
            "with open(__file__) as dumps:\n    pass",
            "try:\n    pass\nexcept Exception as dumps:\n    pass",
            "if (dumps := 1):\n    pass",
            "print([(dumps := i) for i in range(1)])",
            "del dumps",
            "from json import dumps",
            "def f() -> None:\n    global dumps\n    dumps = 1",
            "def f() -> None:\n    global dumps\n    del dumps",
            // a binding that is not a name node: only the scope's own table shows it
            "def f() -> None:\n    global dumps\n    def dumps() -> None:\n        pass",
            "def f() -> None:\n    global dumps\n    import json as dumps",
            "class C:\n    global dumps\n    dumps = 1",
            "match [1]:\n    case [dumps]:\n        pass",
        ] {
            let source = format!("from json import dumps\n{rebinding}\nprint(dumps)\n");
            assert_eager(&source, &transpile_polyfill(&source));
        }
    }

    /// a class body reads a name it binds itself from its own namespace and then the
    /// module's — never from a function around it — so a read the body has not bound yet
    /// reads the import, even where an enclosing function binds the name
    #[test]
    fn polyfill_a_class_body_read_before_its_own_binding_reads_the_module() {
        let out = transpile_polyfill(indoc! {"
            from json import dumps

            def outer() -> object:
                dumps = 1
                class Body:
                    seen = dumps
                    dumps = 2
                return Body.seen
        "});
        assert!(out.contains("seen = _by_lazy.dumps"), "{out}");
    }

    /// a read the body has bound on some paths and not on others finds either
    #[test]
    fn polyfill_a_class_body_that_may_have_bound_the_name_keeps_it_eager() {
        let source = indoc! {"
            from json import dumps

            def flip() -> bool:
                return True

            class Body:
                if flip():
                    dumps = 1
                seen = dumps
        "};
        assert_eager(source, &transpile_polyfill(source));
    }

    /// `f"{x=}"` prints the expression as written, and a t-string's `Interpolation` keeps
    /// it, so a read there cannot be written as anything else
    #[test]
    fn polyfill_a_name_whose_text_python_keeps_stays_eager() {
        let source = "from json import dumps\nprint(f\"{dumps=}\")\n";
        assert_eager(source, &transpile_polyfill(source));
        let source = "from json import dumps\nprint(t\"{dumps}\")\n";
        let out = transpile(
            source,
            &Config {
                lazy_imports: true,
                bind_ty_extensions: true,
                min_version: PythonVersion::from((3, 14)),
                ..Config::test_default()
            },
        )
        .unwrap();
        assert_eager(source, &out);
    }

    /// a name beginning with two underscores could be one the holder's own type answers
    #[test]
    fn polyfill_a_name_beginning_with_two_underscores_stays_eager() {
        let out = transpile_polyfill("from json import __doc__ as __text\nprint(__text)\n");
        assert!(
            out.contains("from json import __doc__ as __text\n") && !out.contains("_by_lazy"),
            "{out}"
        );
    }

    /// a star import can bind any name unseen, and a module's own `__getattr__` or
    /// `__dir__` is where a deferred import would be served from
    #[test]
    fn polyfill_a_module_that_could_rebind_a_name_unseen_defers_nothing() {
        for source in [
            "from os import *\nfrom json import dumps\nprint(dumps)\n",
            "from json import dumps\ndef __getattr__(name: str) -> object:\n    return dumps\n",
            "from json import dumps\ndef __dir__() -> list[str]:\n    return [str(dumps)]\n",
        ] {
            assert_eager(source, &transpile_polyfill(source));
        }
    }

    /// a deferred name is served to other modules, and declared to the holder so that a read
    /// before its import has run is the `NameError` python raises
    #[test]
    fn polyfill_the_holder_is_made_ahead_of_the_module_body() {
        let out = transpile_polyfill("\"\"\"doc\"\"\"\nfrom json import dumps, loads as parse\n");
        let holder = out.find("_by_lazy = _LazyFrom(globals(), (\"dumps\", \"parse\"))\n");
        let statement = out
            .find("_lazy_from(_by_lazy, \"json\", {\"dumps\": \"dumps\", \"parse\": \"loads\"})\n");
        assert!(
            holder.zip(statement).is_some_and(|(h, s)| h < s),
            "got:\n{out}"
        );
        assert!(
            out.contains("__getattr__ = _by_lazy.__by_getattr__\n"),
            "{out}"
        );
        assert!(out.contains("__dir__ = _by_lazy.__by_dir__\n"), "{out}");
        assert!(out.starts_with("\"\"\"doc\"\"\"\n"), "{out}");
    }

    /// the replacement keeps the statement's height, so every line after it keeps its number
    #[test]
    fn polyfill_a_multi_line_import_keeps_its_height() {
        let out =
            transpile_polyfill("from json import (\n    dumps,\n    loads,\n)\nprint(dumps)\n");
        assert!(
            out.ends_with(
                "_lazy_from(_by_lazy, \"json\", {\"dumps\": \"dumps\", \"loads\": \"loads\"})\n\n\n\n\
                 print(_by_lazy.dumps)\n"
            ),
            "got:\n{out}"
        );
    }

    /// the module binds `globals` to something of its own, so the holder reads the builtin
    /// under a name of its own
    #[test]
    fn polyfill_the_holder_reads_the_builtin_globals() {
        let out = transpile_polyfill(
            "from json import dumps\n\ndef globals() -> int:\n    return 1\n\nprint(dumps)\n",
        );
        assert!(
            out.contains("from builtins import globals as _globals\n")
                && out.contains("_by_lazy = _LazyFrom(_globals(), (\"dumps\",))"),
            "got:\n{out}"
        );
    }

    /// a type parameter's bound that reads a name of the class it stands in is written ahead
    /// of the class, as a string `TypeVar` keeps as a forward reference. python evaluates that
    /// string against the module's namespace when anything evaluates it, so every name it
    /// reads is bound where it is imported
    #[test]
    fn polyfill_a_name_a_written_forward_reference_reads_stays_eager() {
        let out = transpile_polyfill(indoc! {"
            from json import JSONDecoder

            class C:
                class Inner: ...
                def m[T: dict[JSONDecoder, Inner]](self, x: T) -> T: ...
        "});
        assert!(
            out.contains("bound=\"dict[JSONDecoder, C.Inner]\"")
                && out.contains("from json import JSONDecoder\n")
                && !out.contains("\"JSONDecoder\": "),
            "{out}"
        );
    }

    /// a string `.by` reads as a literal type is written as one, and names nothing
    #[test]
    fn polyfill_a_string_type_argument_names_nothing() {
        let out = transpile_polyfill(
            "from json import JSONDecoder\nAlias = list[\"JSONDecoder\"]\nprint(JSONDecoder)\n",
        );
        assert!(
            out.contains("_lazy_from(_by_lazy, \"json\", {\"JSONDecoder\": \"JSONDecoder\"})"),
            "{out}"
        );
    }

    /// every name a recorded quote reads is collected, and a string inside one is a value
    #[test]
    fn forward_reference_names_reads_every_name_a_quote_reads() {
        let quotes = [
            "A".to_owned(),
            "B | None".to_owned(),
            "Callable[[C], D]".to_owned(),
            "tuple[E, Literal[\"NotAName\"]]".to_owned(),
            "not an expression(".to_owned(),
        ];
        let mut names = super::forward_reference_names(&quotes);
        names.sort();
        names.dedup();
        assert_eq!(
            names,
            ["A", "B", "C", "Callable", "D", "E", "Literal", "tuple"]
        );
    }

    #[test]
    fn annotation_names_reads_the_annotations_python_keeps() {
        use ruff_python_parser::parse_module;

        let source = indoc! {"
            a: A = 1
            type Alias = NotAnAnnotation

            class C[T: NotABound]:
                b: B
                def method(self, c: C, *d: D, **e: E) -> F:
                    local: NotKept = 1
                    class Nested:
                        g: G

            def quoted(h: \"list[H]\", i: \"not an expression(\") -> None:
                pass
        "};
        let parsed = parse_module(source).unwrap();
        let mut names = super::annotation_names(parsed.suite(), source);
        names.sort();
        names.dedup();
        assert_eq!(names, ["A", "B", "C", "D", "E", "F", "G", "H", "list"]);
    }

    #[test]
    fn polyfill_multi_name_all_unlazifiable_stays_written() {
        // nothing to lazify, so the statement is left exactly as it was rather
        // than being reconstructed
        let out = transpile_polyfill("import sys, os.path\n");
        assert_eq!(out, "import sys, os.path\n");
    }

    #[test]
    fn polyfill_multi_name_nested_indent_preserved() {
        check_polyfill_body(
            indoc! {"
                if True:
                    import math, sys
            "},
            indoc! {"
                if True:
                    import sys
                    math = _lazy_module(\"math\")
            "},
        );
    }

    #[test]
    fn polyfill_lazy_keyword_lazifies() {
        // `lazy import os` on default config: keyword stripped, polyfill applied
        check_polyfill_body("lazy import os\n", "os = _lazy_module(\"os\")\n");
    }

    #[test]
    fn passthrough_in_python_mode() {
        let py = transpile(
            "import os\n",
            &Config {
                is_python: true,
                ..Config {
                    lazy_imports: true,
                    bind_ty_extensions: true,
                    ..Config::test_default()
                }
            },
        )
        .unwrap();
        assert_eq!(py, "import os\n");
    }

    /// a stub is read by a checker and never executed. an import in one declares
    /// the binding it makes, where a deferred one would declare a call result
    #[test]
    fn a_stub_keeps_its_imports_as_written() {
        let source = indoc! {"
            import json
            from dataclasses import dataclass
            from ty_extensions import Intersection
            lazy import csv
        "};
        for min_version in [PythonVersion::PY310, PythonVersion::from((3, 15))] {
            let config = Config {
                is_stub: true,
                min_version,
                ..cfg_315()
            };
            assert_eq!(
                transpile(source, &config).unwrap(),
                indoc! {"
                    import json
                    from dataclasses import dataclass
                    from ty_extensions import Intersection
                    import csv
                "},
                "for {min_version}"
            );
        }
    }

    // ---- `eager`, and lazy imports turned off ----

    fn check_eager_off(input: &str, min_version: (u8, u8), expected: &str) {
        let config = Config {
            min_version: PythonVersion::from(min_version),
            ..Config::test_default()
        };
        assert_eq!(transpile(input, &config).unwrap(), expected);
    }

    #[test]
    fn keyword_eager_import_runs_where_it_is_written() {
        check(
            "eager import os\nimport json\n",
            "import os\nlazy import json\n",
        );
    }

    #[test]
    fn keyword_eager_from_import_runs_where_it_is_written() {
        check(
            "eager from PySide6.QtCore import QObject\neager from __feature__ import snake_case, true_property\nfrom os import path\n",
            "from PySide6.QtCore import QObject\nfrom __feature__ import snake_case, true_property\nlazy from os import path\n",
        );
    }

    #[test]
    fn keyword_eager_dotted_import_without_alias() {
        check("eager import os.path\n", "import os.path\n");
    }

    #[test]
    fn keyword_eager_import_in_a_block() {
        check(
            "if True:\n    eager import os\nimport json\n",
            "if True:\n    import os\nlazy import json\n",
        );
    }

    #[test]
    fn eager_import_where_nothing_is_deferred() {
        check(
            "def f():\n    eager import os\n",
            "def f():\n    import os\n",
        );
    }

    #[test]
    fn polyfill_eager_import_runs_where_it_is_written() {
        check_polyfill_body(
            "eager import other\nimport second\n",
            "import other\nsecond = _lazy_module(\"second\")\n",
        );
    }

    #[test]
    fn polyfill_eager_from_import_keeps_its_names_together() {
        check_polyfill_body(
            "eager from feature import a, b\nfrom json import dumps\n\ndumps(a, b)\n",
            "from feature import a, b\n_lazy_from(_by_lazy, \"json\", {\"dumps\": \"dumps\"})\n\n_by_lazy.dumps(a, b)\n",
        );
    }

    #[test]
    fn lazy_imports_off_runs_every_import_where_it_is_written() {
        for version in [(3, 10), (3, 15)] {
            check_eager_off(
                "import os\nfrom json import dumps\n\ndumps(os)\n",
                version,
                "import os\nfrom json import dumps\n\ndumps(os)\n",
            );
        }
    }

    #[test]
    fn lazy_imports_off_keeps_a_written_lazy_keyword() {
        check_eager_off(
            "lazy import os\nimport json\n",
            (3, 15),
            "lazy import os\nimport json\n",
        );
    }

    #[test]
    fn lazy_imports_off_defers_a_written_lazy_import_by_polyfill() {
        let out = transpile("lazy import other\nimport json\n", &Config::test_default()).unwrap();
        assert!(
            out.ends_with("other = _lazy_module(\"other\")\nimport json\n"),
            "expected the `lazy` import deferred and the other left as written, got:\n{out}"
        );
    }

    #[test]
    fn lazy_imports_off_still_binds_ty_extensions_names() {
        let out = transpile(
            "from ty_extensions import Intersection\n",
            &Config {
                bind_ty_extensions: true,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("Intersection = _ByIntersection"),
            "a `ty_extensions` name has no module to import at run time, got:\n{out}"
        );
        assert!(
            !out.contains("from ty_extensions import"),
            "a `ty_extensions` import must not reach the runtime, got:\n{out}"
        );
    }

    #[test]
    fn eager_module_import() {
        check_eager_off("eager import os\n", (3, 10), "import os\n");
    }

    #[test]
    fn eager_from_import() {
        check_eager_off(
            "eager from os import path, sep\n",
            (3, 10),
            "from os import path, sep\n",
        );
    }

    #[test]
    fn eager_aliased_and_relative() {
        check_eager_off(
            "eager import os.path as p\neager from . import x as y\n",
            (3, 10),
            "import os.path as p\nfrom . import x as y\n",
        );
    }

    #[test]
    fn eager_export() {
        check_eager_off("eager from x export y\n", (3, 10), "from x import y as y\n");
    }

    #[test]
    fn eager_line_continuation() {
        check(
            "eager \\\n    import os\nimport json\n",
            "import os\nlazy import json\n",
        );
    }

    #[test]
    fn lazy_line_continuation_where_nothing_is_deferred() {
        check(
            "def f():\n    lazy \\\n        import os\n",
            "def f():\n    import os\n",
        );
    }

    /// what marks an import eager is the statement it is written on, not the name it
    /// binds: another import of the same name is deferred as it is written
    #[test]
    fn keyword_eager_import_leaves_another_import_of_the_name_deferred() {
        check(
            "if a:\n    eager from json import dumps as heavy\nelse:\n    lazy import heavy\n",
            "if a:\n    from json import dumps as heavy\nelse:\n    lazy import heavy\n",
        );
    }

    #[test]
    fn polyfill_eager_import_leaves_another_import_of_the_name_deferred() {
        check_polyfill_body(
            "if a:\n    eager import heavy\nelse:\n    import heavy\n",
            "if a:\n    import heavy\nelse:\n    heavy = _lazy_module(\"heavy\")\n",
        );
    }

    /// a statement expression is lowered onto statements, which keep the keyword
    #[test]
    fn keyword_eager_import_in_a_statement_expression() {
        let out = transpile(
            "x = match 1:\n    case 1:\n        eager import side\n        2\n",
            &cfg_315(),
        )
        .unwrap();
        assert!(
            out.contains("        import side\n") && !out.contains("lazy import side"),
            "the import should run where it is written, got:\n{out}"
        );
    }

    #[test]
    fn polyfill_eager_import_in_a_statement_expression() {
        let out = transpile(
            "x = if True:\n    eager import side\n    1\nelse:\n    2\n",
            &Config {
                lazy_imports: true,
                ..Config::test_default()
            },
        )
        .unwrap();
        assert!(
            out.contains("    import side\n") && !out.contains("_lazy_module(\"side\")"),
            "the import should run where it is written, got:\n{out}"
        );
    }
}
