//! basedpython: what a declaration says about throwing away the result of a call to it
//!
//! A declaration says it with `@ignorable_return_value` or `@must_use_return_value`. A
//! declaration nobody can decorate — one in a third-party package or the standard library — is
//! said the same of by the `ignorable-return-value` and `must-use-return-value` settings, which
//! name it, its class or its module.
//!
//! Each level a declaration is marked at is read in turn, the most specific first: the function
//! itself, then the class whose body defines it, then the module it is declared in, innermost
//! package first. The first level that marks it decides, and at one level `must_use` wins over
//! `ignorable`, whichever spelled them, as two decorators on one declaration do. A declaration
//! marked at none of them answers as the member it overrides does.

use ty_module_resolver::{Module, ModuleName, file_to_module, resolve_module_confident};
use ty_python_core::definition::Definition;
use ty_python_core::{ProgramFile, semantic_index};

pub use crate::types::infer::builder::return_value_use::discarded_result;

use crate::Db;
use crate::types::class::{ClassLiteral, ClassType, StaticClassLiteral};
use crate::types::function::{FunctionDecorators, FunctionType, KnownFunction};
use crate::types::infer::nearest_enclosing_class;
use crate::types::{MemberLookupPolicy, ProgramEnvironment, Type};

/// What a declaration says about discarding the result of a call to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum ReturnValueMarker {
    Ignorable,
    MustUse,
}

impl ReturnValueMarker {
    /// What a declaration marked by both `self` and `other` at one level says: `must_use` is the
    /// more specific of the two, since it is only ever written to take an `ignorable` back.
    fn and(self, other: Self) -> Self {
        if self == Self::MustUse || other == Self::MustUse {
            Self::MustUse
        } else {
            Self::Ignorable
        }
    }

    fn and_maybe(left: Option<Self>, right: Option<Self>) -> Option<Self> {
        match (left, right) {
            (Some(left), Some(right)) => Some(left.and(right)),
            (left, right) => left.or(right),
        }
    }
}

/// A declaration an entry of the `ignorable-return-value` or `must-use-return-value` setting
/// names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum MarkedDeclaration<'db> {
    /// a module or package, standing for everything declared in it
    Module(Module<'db>),
    /// a class, standing for its constructor and the methods its body defines
    Class(StaticClassLiteral<'db>),
    /// a function or method, identified by its last definition
    Function(Definition<'db>),
}

/// The declaration the dotted `name` names, as an import of it, or an attribute access on one,
/// would reach it.
///
/// The longest leading part of `name` that is a module is imported, and the rest is looked up
/// as attributes on it, so a name re-exported by a package is found where the package exports
/// it: `requests.post` is the function `requests.api` defines. `None` when nothing by that name
/// exists, or it is not a module, class or function.
pub(crate) fn resolve_marked_declaration<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    name: &str,
) -> Option<MarkedDeclaration<'db>> {
    let components: Vec<&str> = name.split('.').collect();
    let resolver = env.resolver_environment(db);
    let (module, rest) = (1..=components.len()).rev().find_map(|length| {
        let module_name = ModuleName::new(&components[..length].join("."))?;
        let module = resolve_module_confident(db, resolver, &module_name)?;
        Some((module, &components[length..]))
    })?;
    if rest.is_empty() {
        return Some(MarkedDeclaration::Module(module));
    }

    // a package's attributes include the submodules it imports itself, which is all an
    // attribute access on it from configuration can see
    let importing_file = ProgramFile::new(db, module.file(db)?, env.program(db));
    let mut ty = Type::module_literal(db, importing_file, module);
    for component in rest {
        // a name is reached through the modules and classes that declare it, never an
        // instance, whose attribute is one of its class's members for every instance alike
        if !matches!(
            ty,
            Type::ModuleLiteral(_) | Type::ClassLiteral(_) | Type::GenericAlias(_)
        ) {
            return None;
        }
        ty = ty
            .member(db, env, component)
            .place
            .ignore_possibly_undefined()?;
    }
    match ty {
        Type::ModuleLiteral(module) => Some(MarkedDeclaration::Module(module.module(db))),
        Type::ClassLiteral(class) => class.as_static().map(MarkedDeclaration::Class),
        Type::GenericAlias(alias) => ClassType::Generic(alias)
            .class_literal(db)
            .as_static()
            .map(MarkedDeclaration::Class),
        Type::FunctionLiteral(function) => {
            Some(MarkedDeclaration::Function(function.last_definition(db)))
        }
        // a classmethod looked up on its class is already bound to it
        Type::BoundMethod(method) => method
            .function(db)
            .map(|function| MarkedDeclaration::Function(function.last_definition(db))),
        _ => None,
    }
}

/// Whether the dotted `name` names a module, class or function, as an entry of the
/// `ignorable-return-value` and `must-use-return-value` settings has to.
pub fn names_a_marked_declaration<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    name: &str,
) -> bool {
    resolve_marked_declaration(db, env, name).is_some()
}

/// The declarations the settings that apply to a file mark, each with what it is marked as.
#[derive(Debug, Clone, PartialEq, Eq, Default, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct ConfiguredMarkers<'db> {
    entries: Box<[(MarkedDeclaration<'db>, ReturnValueMarker)]>,
}

impl<'db> ConfiguredMarkers<'db> {
    fn marking(
        &self,
        mut names: impl FnMut(&MarkedDeclaration<'db>) -> bool,
    ) -> Option<ReturnValueMarker> {
        self.entries
            .iter()
            .filter(|(declaration, _)| names(declaration))
            .map(|(_, marker)| *marker)
            .reduce(ReturnValueMarker::and)
    }

    fn function(&self, db: &'db dyn Db, function: FunctionType<'db>) -> Option<ReturnValueMarker> {
        self.marking(|declaration| {
            matches!(declaration, MarkedDeclaration::Function(definition)
                if function.contains_definition(db, *definition))
        })
    }

    fn class(&self, class: StaticClassLiteral<'db>) -> Option<ReturnValueMarker> {
        self.marking(|declaration| *declaration == MarkedDeclaration::Class(class))
    }

    /// What the innermost configured module or package containing `module` is marked as.
    fn module(&self, db: &'db dyn Db, module: Module<'db>) -> Option<ReturnValueMarker> {
        let name = module.name(db);
        let mut innermost: Option<(usize, ReturnValueMarker)> = None;
        for (declaration, marker) in &self.entries {
            let MarkedDeclaration::Module(configured) = declaration else {
                continue;
            };
            let configured = configured.name(db);
            if !name.starts_with(configured) {
                continue;
            }
            let depth = configured.components().count();
            innermost = match innermost {
                Some((deepest, _)) if deepest > depth => innermost,
                Some((deepest, deepest_marker)) if deepest == depth => {
                    Some((depth, deepest_marker.and(*marker)))
                }
                _ => Some((depth, *marker)),
            };
        }
        innermost.map(|(_, marker)| marker)
    }
}

/// The declarations the `ignorable-return-value` and `must-use-return-value` settings for `file`
/// mark, resolved as `file` resolves imports. An entry that names nothing marks nothing; the
/// project's settings check reports it.
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
pub(crate) fn configured_markers<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> ConfiguredMarkers<'db> {
    let settings = db.analysis_settings(file.file(db));
    let env = ProgramEnvironment::from_file(file);
    let mut entries = Vec::new();
    for (names, marker) in [
        (
            &settings.ignorable_return_value,
            ReturnValueMarker::Ignorable,
        ),
        (&settings.must_use_return_value, ReturnValueMarker::MustUse),
    ] {
        entries.extend(
            names
                .iter()
                .filter_map(|name| Some((resolve_marked_declaration(db, &env, name)?, marker))),
        );
    }
    let entries = entries.into_boxed_slice();
    ConfiguredMarkers { entries }
}

/// What a function's own declaration says, and where to look when it says nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
struct FunctionMarkers<'db> {
    /// the function's own decorators
    decorated: Option<ReturnValueMarker>,
    /// the class whose body defines the function
    class: Option<StaticClassLiteral<'db>>,
    /// the member of a base class the function overrides
    overridden: Option<FunctionType<'db>>,
}

/// Tracked because answering it for a function defined in a class body reads that module's
/// semantic index, and this is asked once per discarded call.
#[salsa::tracked(heap_size=ruff_memory_usage::heap_size)]
fn function_markers<'db>(db: &'db dyn Db, function: FunctionType<'db>) -> FunctionMarkers<'db> {
    let decorated = ReturnValueMarker::and_maybe(
        function
            .has_known_decorator(db, FunctionDecorators::IGNORABLE_RETURN_VALUE)
            .then_some(ReturnValueMarker::Ignorable),
        function
            .has_known_decorator(db, FunctionDecorators::MUST_USE_RETURN_VALUE)
            .then_some(ReturnValueMarker::MustUse),
    );
    let overload = function.literal(db).last_definition;
    let index = semantic_index(db, overload.program_file(db));
    let class = nearest_enclosing_class(db, index, overload.body_scope(db));
    let overridden = class.and_then(|class| overridden_member(db, class, function.name(db)));
    FunctionMarkers {
        decorated,
        class,
        overridden,
    }
}

/// The function a member `name` of `class` overrides, if it overrides one.
fn overridden_member<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    name: &str,
) -> Option<FunctionType<'db>> {
    let literal = ClassLiteral::Static(class);
    let mut ancestors = literal.iter_mro(db);
    // the class itself declares the override; what it overrides is above it
    ancestors.next();

    let env = ProgramEnvironment::from_scope(class.body_scope(db));
    let overridden =
        literal.class_member_from_mro(db, &env, name, MemberLookupPolicy::default(), ancestors);
    match overridden.place.ignore_possibly_undefined() {
        Some(Type::FunctionLiteral(overridden)) => Some(overridden),
        _ => None,
    }
}

/// The module `file` is, if it is one.
fn module_of<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> Option<Module<'db>> {
    file_to_module(db, file.resolver_file(db))
}

/// What `function` is marked as, see the module docs for the order the levels are read in.
fn function_marker<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    configured: &ConfiguredMarkers<'db>,
) -> Option<ReturnValueMarker> {
    let markers = function_markers(db, function);
    if let Some(marker) =
        ReturnValueMarker::and_maybe(markers.decorated, configured.function(db, function))
    {
        return Some(marker);
    }
    // a method takes the marker of the class body it is defined in, which is how one
    // `@ignorable_return_value` covers every method of a fluent builder
    if let Some(class) = markers.class
        && let Some(marker) = class_level_marker(db, class, configured)
    {
        return Some(marker);
    }
    if let Some(module) = module_of(db, function.program_file(db))
        && let Some(marker) = configured.module(db, module)
    {
        return Some(marker);
    }
    // a caller holding the base class was allowed to drop what the base declared, and an
    // override cannot take that back — `os._Environ.setdefault` is the
    // `MutableMapping.setdefault` a caller wrote against. an override that really does produce
    // a result worth keeping says so with `@must_use_return_value`, which is read before this
    function_marker(db, markers.overridden?, configured)
}

/// What the class body of `class` marks the functions it defines, and its constructor, as.
fn class_level_marker<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    configured: &ConfiguredMarkers<'db>,
) -> Option<ReturnValueMarker> {
    let decorated = class
        .known_function_decorators(db)
        .filter_map(|decorator| match decorator {
            KnownFunction::IgnorableReturnValue => Some(ReturnValueMarker::Ignorable),
            KnownFunction::MustUseReturnValue => Some(ReturnValueMarker::MustUse),
            _ => None,
        })
        .reduce(ReturnValueMarker::and);
    ReturnValueMarker::and_maybe(decorated, configured.class(class))
}

/// What constructing `class` is marked as.
fn class_marker<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    configured: &ConfiguredMarkers<'db>,
) -> Option<ReturnValueMarker> {
    class_level_marker(db, class, configured).or_else(|| {
        let module = module_of(db, class.definition(db).program_file(db))?;
        configured.module(db, module)
    })
}

/// What the declaration behind `callee` says about discarding the result of a call to it.
///
/// A callable with no declaration behind it — a `Callable[[], int]` parameter, an instance with
/// a `__call__` — has nothing that could carry a marker, so it says nothing.
pub(crate) fn callee_marker<'db>(
    db: &'db dyn Db,
    callee: Type<'db>,
    configured: &ConfiguredMarkers<'db>,
) -> Option<ReturnValueMarker> {
    match callee {
        Type::FunctionLiteral(function) => function_marker(db, function, configured),
        Type::BoundMethod(bound) => function_marker(db, bound.function(db)?, configured),
        Type::ClassLiteral(class) => class_marker(db, class.as_static()?, configured),
        Type::GenericAlias(alias) => class_marker(
            db,
            ClassType::Generic(alias).class_literal(db).as_static()?,
            configured,
        ),
        _ => None,
    }
}

/// Whether `ty` is the `@ignorable_return_value` marker, as `ty_extensions` and
/// `basedpython.markers` declare it.
pub fn is_ignorable_return_value_marker<'db>(db: &'db dyn Db, ty: Type<'db>) -> bool {
    matches!(ty, Type::FunctionLiteral(function)
        if function.is_known(db, KnownFunction::IgnorableReturnValue))
}

/// The declaration that answers for a discarded call result, as
/// [`discarded_result`] finds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscardedResult<'db> {
    pub declaration: CalleeDeclaration<'db>,
    /// a name the `ignorable-return-value` setting names the declaration by, read as the
    /// setting reads it: the name the call reached it by through an import where that names it,
    /// and otherwise the name it is declared under. `None` when neither names it
    pub listed_name: Option<String>,
}

/// The declaration behind a callee: the function a bound method binds, the class a generic
/// alias specializes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalleeDeclaration<'db> {
    Function(FunctionType<'db>),
    Class(StaticClassLiteral<'db>),
}

impl<'db> CalleeDeclaration<'db> {
    pub(crate) fn of(db: &'db dyn Db, callee: Type<'db>) -> Option<Self> {
        match callee {
            Type::FunctionLiteral(function) => Some(Self::Function(function)),
            Type::BoundMethod(bound) => Some(Self::Function(bound.function(db)?)),
            Type::ClassLiteral(class) => Some(Self::Class(class.as_static()?)),
            Type::GenericAlias(alias) => Some(Self::Class(
                ClassType::Generic(alias).class_literal(db).as_static()?,
            )),
            _ => None,
        }
    }

    /// The definition a decorator marking the declaration is written on: a class's own, and of
    /// an overloaded function the implementation, or the first overload where there is none,
    /// as a marker on any of them marks them all.
    pub fn marked_definition(self, db: &'db dyn Db) -> Definition<'db> {
        match self {
            Self::Function(function) => {
                let (overloads, implementation) = function.overloads_and_implementation(db);
                implementation
                    .or_else(|| overloads.first().copied())
                    .map_or_else(|| function.definition(db), |literal| literal.definition(db))
            }
            Self::Class(class) => class.definition(db),
        }
    }

    fn program_file(self, db: &'db dyn Db) -> ProgramFile<'db> {
        match self {
            Self::Function(function) => function.program_file(db),
            Self::Class(class) => class.definition(db).program_file(db),
        }
    }

    /// Whether the declaration is part of the project being checked, rather than of a package
    /// it uses or the standard library. A file no import reaches, a script or a notebook, is
    /// one the project checks itself.
    pub fn is_first_party(self, db: &'db dyn Db) -> bool {
        module_of(db, self.program_file(db)).is_none_or(|module| {
            module
                .search_path(db)
                .is_some_and(ty_module_resolver::SearchPath::is_first_party)
        })
    }

    /// The dotted name the declaration is declared under: its module, the classes enclosing
    /// it and its own name.
    pub(crate) fn qualified_name(self, db: &'db dyn Db) -> String {
        let (scope, name) = match self {
            Self::Function(function) => (function.definition(db).scope(db), function.name(db)),
            Self::Class(class) => (class.definition(db).scope(db), class.name(db)),
        };
        let mut components = crate::types::display::qualified_name_components_from_scope(db, scope);
        components.push(name.to_string());
        components.join(".")
    }

    /// Whether `declaration` is this one.
    pub(crate) fn is(self, db: &'db dyn Db, declaration: MarkedDeclaration<'db>) -> bool {
        match (self, declaration) {
            (Self::Function(function), MarkedDeclaration::Function(definition)) => {
                function.contains_definition(db, definition)
            }
            (Self::Class(class), MarkedDeclaration::Class(marked)) => class == marked,
            _ => false,
        }
    }
}
