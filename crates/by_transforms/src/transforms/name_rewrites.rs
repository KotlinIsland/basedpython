//! the names a lowering of a *name* writes: what each read of a type parameter the generics
//! polyfill declares, and of a symbol a visibility keyword renames, is written as
//!
//! ```by
//! class C[T]:
//!     def m(self, x: (T) -> int): ...
//! ```
//!
//! below python 3.12 is
//!
//! ```python
//! _T = TypeVar("_T")
//! class C(Generic[_T]):
//!     def m(self, x: Callable[[_T], int]): ...
//! ```
//!
//! which binding a name reads is the checker's answer, for each read by itself: a local class, a
//! lambda's parameter, a comprehension's target or a nested generic's own type parameter spelled
//! like an outer type parameter is a different binding. the answers are taken once for the
//! module, ahead of every pass. each rewrite is an edit of the name alone, and a lowering that
//! prints a type whole writes the rewrites of the names in it
//! ([`CallableSyntax`](super::callable::CallableSyntax)), so no lowering renames a name it finds
//! in text
//!
//! a type that moves to module scope, into a class a synthesized type is named as, reads a type
//! parameter by the name it has there: the polyfill's, or the parameter read off the generic,
//! `C.__type_params__[0]`, for a list kept as native syntax. it reads a name a class body binds
//! through the class, `C.Inner`

use std::collections::{HashMap, HashSet};

use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{Expr, ExprName, Stmt, StmtClassDef};
use ruff_text_size::{Ranged, TextRange};
use ty_python_semantic::types::NameResolution;

use super::ast_driver::{Lowering, PassContext, TypeAwarePass};
use super::generics::{PolyfilledTypeParams, keeps_its_name, some_hole};
use super::modifiers::{ClassPlace, renamed_class};
use super::repeated_underscore::WrittenNames;
use super::type_is::replaced_guard;
use crate::type_info::TypeInfo;

/// what each name a lowering renames is written as
#[derive(Debug, Default)]
pub(crate) struct NameRewrites {
    /// each rewrite where the name stands, by where it starts
    in_place: Vec<(TextRange, String)>,
    /// each rewrite in a type that moves to module scope, by where it starts: those of
    /// [`Self::in_place`], with each type parameter and class-level name that module scope
    /// reaches read as it reads it
    hoisted: Vec<(TextRange, String)>,
    /// the reads among [`Self::in_place`] that are of a type parameter
    type_parameters: Vec<(TextRange, String)>,
    /// what each parameter of a list the polyfill declares is written as, by the list's range
    lists: HashMap<TextRange, HashMap<String, String>>,
    /// what each parameter of a list is read as from module scope, by the list's range
    hoisted_lists: HashMap<TextRange, HashMap<String, String>>,
}

impl NameRewrites {
    /// the rewrites of the names of `stmts`, where `polyfilled` says how each type-parameter list
    /// is declared and `visibility` are the rewrites a visibility keyword asks for
    pub(crate) fn collect(
        stmts: &[Stmt],
        types: &dyn TypeInfo,
        source: &str,
        polyfilled: &PolyfilledTypeParams,
        visibility: &[(TextRange, String)],
        written: WrittenNames,
    ) -> Self {
        let mut reads = Reads {
            types,
            source,
            written,
            polyfilled,
            visibility,
            scopes: Vec::new(),
            variants_of: None,
            holes: Vec::new(),
            replaced: HashSet::new(),
            generics: HashMap::new(),
            in_place: HashMap::new(),
            hoisted: HashMap::new(),
        };
        reads.visit_body(stmts);
        let sorted = |mut rewrites: Vec<(TextRange, String)>| {
            rewrites.sort_by_key(|(range, _)| (range.start(), range.end()));
            rewrites
        };
        let type_parameters = sorted(reads.in_place.into_iter().collect());
        Self {
            in_place: sorted([type_parameters.as_slice(), visibility].concat()),
            hoisted: sorted(
                visibility
                    .iter()
                    .filter(|(range, _)| !reads.hoisted.contains_key(range))
                    .cloned()
                    .chain(reads.hoisted.clone())
                    .collect(),
            ),
            type_parameters,
            lists: polyfilled.lists().collect(),
            hoisted_lists: polyfilled.hoisted_lists().collect(),
        }
    }

    /// the rewrites of the names inside `range`, as they are written where they stand
    pub(crate) fn within(&self, range: TextRange) -> &[(TextRange, String)] {
        within(&self.in_place, range)
    }

    /// the rewrites of the names inside `range`, as they are written in a type that moves to
    /// module scope
    pub(crate) fn hoisted_within(&self, range: TextRange) -> &[(TextRange, String)] {
        within(&self.hoisted, range)
    }

    /// what the parameter `name` of the list at `list` is written as, where the polyfill declares
    /// it
    pub(crate) fn type_parameter(&self, list: TextRange, name: &str) -> Option<&str> {
        self.lists.get(&list)?.get(name).map(String::as_str)
    }

    /// what the parameter `name` of the list at `list` is read as from module scope
    pub(crate) fn hoisted_type_parameter(&self, list: TextRange, name: &str) -> Option<&str> {
        self.hoisted_lists.get(&list)?.get(name).map(String::as_str)
    }
}

/// the part of `rewrites` inside `range`
fn within(rewrites: &[(TextRange, String)], range: TextRange) -> &[(TextRange, String)] {
    let start = rewrites.partition_point(|(rewrite, _)| rewrite.start() < range.start());
    let end = rewrites.partition_point(|(rewrite, _)| rewrite.start() < range.end());
    let found = &rewrites[start..end];
    // names do not overlap, so only the last can reach past the end
    match found.split_last() {
        Some(((last, _), rest)) if last.end() > range.end() => rest,
        _ => found,
    }
}

/// finds each read of a type parameter
struct Reads<'a> {
    types: &'a dyn TypeInfo,
    source: &'a str,
    /// the rewrites a visibility keyword asks for
    visibility: &'a [(TextRange, String)],
    /// the names the module writes, a class a visibility keyword renames among them
    written: WrittenNames<'a>,
    /// the classes and functions around what is being visited, outermost first
    scopes: Vec<Scope<'a>>,
    polyfilled: &'a PolyfilledTypeParams,
    /// the type-parameter list of the enum the class being visited is a variant of
    variants_of: Option<TextRange>,
    /// the span of the `T` of each `some T`, with the list the `some` declares a type parameter
    /// in. the parameter's annotation, a read of that type parameter, stands there too, and is
    /// the polyfill's to write
    holes: Vec<(TextRange, TextRange)>,
    /// each return annotation that is a guard replaced whole, `-> asserts x is T` by `-> None`,
    /// whose names the output doesn't hold
    replaced: HashSet<TextRange>,
    /// the type-parameter list of each generic class
    generics: HashMap<String, TextRange>,
    in_place: HashMap<TextRange, String>,
    hoisted: HashMap<TextRange, String>,
}

/// a class or function around a read
enum Scope<'a> {
    Function,
    Class {
        class: &'a StmtClassDef,
        /// the names its body binds
        names: HashSet<String>,
        /// whether it is bound under its own name, and to itself
        keeps_its_name: bool,
    },
}

impl<'a> Scope<'a> {
    fn of_class(class: &'a StmtClassDef, source: &str) -> Self {
        Self::Class {
            class,
            names: class
                .body
                .iter()
                .flat_map(|stmt| crate::runtime::bindings(stmt).into_keys())
                .collect(),
            keeps_its_name: keeps_its_name(source, &class.decorator_list),
        }
    }
}

impl Reads<'_> {
    /// record how module scope reads `name`, where a class body binds it
    fn read_class_level(&mut self, name: &ExprName) {
        let bound_by_one = self.scopes.iter().any(
            |scope| matches!(scope, Scope::Class { names, .. } if names.contains(name.id.as_str())),
        );
        if !bound_by_one || name.range.is_empty() {
            return;
        }
        let Some(binding) = self.types.binding_class(name) else {
            return;
        };
        let mut path = Vec::new();
        for (depth, scope) in self.scopes.iter().enumerate() {
            // a class local to a function, or renamed or replaced, is not reached by its name
            let Scope::Class {
                class,
                keeps_its_name: true,
                ..
            } = scope
            else {
                return;
            };
            let place = if depth == 0 {
                ClassPlace::Module
            } else {
                ClassPlace::ClassBody
            };
            path.push(
                renamed_class(self.source, self.written, class, place)
                    .unwrap_or_else(|| class.name.to_string()),
            );
            if class.name.range() == binding {
                let member = self
                    .visibility
                    .iter()
                    .find(|(range, _)| *range == name.range)
                    .map_or(name.id.as_str(), |(_, renamed)| renamed.as_str());
                self.hoisted
                    .insert(name.range, format!("{}.{member}", path.join(".")));
                return;
            }
        }
    }

    fn read(&mut self, name: &ExprName) {
        // a name the parser synthesized has no source to rename
        if name.range.is_empty() || !self.polyfilled.declares(&name.id) {
            return;
        }
        let list = self.types.type_parameter_list(name).or_else(|| {
            // a variant of a generic enum is a class of its own at module scope, whose fields
            // read the enum's parameters, which nothing binds there
            self.variants_of
                .filter(|_| self.types.name_resolution(name) == Some(NameResolution::Unbound))
        });
        let Some(list) = list else {
            return;
        };
        if self.holes.contains(&(name.range, list)) {
            return;
        }
        if let Some(written) = self.polyfilled.name_in(list, &name.id) {
            self.in_place.insert(name.range, written.to_owned());
        }
        if let Some(hoisted) = self.polyfilled.hoisted_name_in(list, &name.id) {
            self.hoisted.insert(name.range, hoisted.to_owned());
        }
    }

    /// the list of the generic enum `class` is a variant of: the enum lowering writes a variant
    /// as a subclass of the enum, with no type parameters of its own
    fn variant_of(&self, class: &StmtClassDef) -> Option<TextRange> {
        if class.type_params.is_some() {
            return None;
        }
        let base = class.arguments.as_ref()?.args.first()?.as_name_expr()?;
        self.generics.get(base.id.as_str()).copied()
    }
}

impl<'ast: 'a, 'a> Visitor<'ast> for Reads<'a> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let Stmt::FunctionDef(function) = stmt
            && let Some(returns) = &function.returns
            && replaced_guard(function).is_some()
        {
            self.replaced.insert(returns.range());
        }
        if let Stmt::FunctionDef(function) = stmt
            && let Some(type_params) = &function.type_params
        {
            self.holes.extend(
                type_params
                    .iter()
                    .filter_map(some_hole)
                    .map(|hole| (hole, type_params.range())),
            );
        }
        let Stmt::ClassDef(class) = stmt else {
            let function = stmt.is_function_def_stmt();
            if function {
                self.scopes.push(Scope::Function);
            }
            walk_stmt(self, stmt);
            if function {
                self.scopes.pop();
            }
            return;
        };
        if let Some(type_params) = &class.type_params {
            self.generics
                .insert(class.name.to_string(), type_params.range());
        }
        let variant_of = self.variant_of(class);
        let outer = std::mem::replace(&mut self.variants_of, variant_of);
        let scope = Scope::of_class(class, self.source);
        self.scopes.push(scope);
        walk_stmt(self, stmt);
        self.scopes.pop();
        self.variants_of = outer;
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        if self.replaced.contains(&expr.range()) {
            return;
        }
        if let Expr::Name(name) = expr {
            self.read(name);
            self.read_class_level(name);
        }
        walk_expr(self, expr);
    }
}

/// writes each read of a type parameter the polyfill declares as the name it is declared under
pub(crate) struct TypeParameterNamePass<'a> {
    pub(crate) names: &'a NameRewrites,
}

impl TypeAwarePass for TypeParameterNamePass<'_> {
    fn lowering(&self) -> Option<Lowering> {
        Some(Lowering::TypeParameterName)
    }

    fn run(&self, _stmts: &[Stmt], _types: &dyn TypeInfo, ctx: &mut PassContext) {
        ctx.text_edits
            .extend(self.names.type_parameters.iter().cloned());
    }
}
