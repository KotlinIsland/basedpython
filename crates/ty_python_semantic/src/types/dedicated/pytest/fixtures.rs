//! Models the semantic relationships that pytest creates between fixtures and parameters.
//!
//! Pytest injects fixture values by matching parameter names to fixtures available in a particular
//! search scope. Ordinary Python name resolution does not represent that relationship: the
//! parameter is a local definition, and the fixture function may be defined in another scope.
//! This module therefore overlays the pytest relationship on top of the parameter's normal
//! Python definition (which is preserved).
//!
//! The model distinguishes four concepts:
//!
//! - A [`FixtureDeclaration`] is a function decorated with pytest's canonical `fixture` or
//!   `yield_fixture` decorator.
//! - A [`FixtureExposure`] is the name under which that declaration is available during fixture
//!   lookup. The decorator's `name` argument can make this differ from the Python binding name.
//! - A [`FixtureRequest`] is an eligible parameter in a collected test or another fixture function.
//! - A [`FixtureBinding`] links a request to the selected declaration and the exposures through
//!   which it was found.
//!
//! For example:
//!
//! ```py
//! import pytest
//!
//! @pytest.fixture(name="database")  # Exposure: the public fixture name is `database`.
//! def make_database():              # Declaration: this decorated function is the fixture identity.
//!     return object()
//!
//! # Request: the parameter asks for the fixture exposed as `database`.
//! # Binding: fixture lookup connects the request to the `make_database` declaration.
//! def test_query(database):
//!     assert database is not None
//! ```
//!
//! We provide two entry points to this model:
//!
//! - [`fixture_bindings_for_parameter`]: Given a parameter definition, it classifies the parameter as
//!   a possible request, inspects fixture search scopes in pytest precedence order, and returns every
//!   equally viable declaration in the first matching scope. Language server and type-inference
//!   features can consume this data without changing general definition, reference or rename behavior
//!   for the parameter.
//! - [`fixture_exposures_for_definition`]: Given a definition, it returns the fixture exposures made
//!   available by that definition, including those reached through imports. Each exposure records the
//!   fixture's public name, canonical declaration, and local and source bindings.

use std::cmp::Ordering;

use itertools::Either;
use ruff_db::files::FileRange;
use ruff_db::files::system_path_to_file;
use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_python_ast::statement_visitor::{StatementVisitor, walk_stmt};
use ruff_python_ast::{self as ast, name::Name};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::FxHashSet;
use ty_module_resolver::{
    ImportingFile, KnownModule, ModuleName, SearchPath, file_to_module, resolve_module,
    resolve_module_for_import_from, stub_file_to_real_module,
};
use ty_python_core::ast_node_ref::AstNodeRef;
use ty_python_core::definition::{Definition, DefinitionKind, ParameterDefinitionNodeKind};
use ty_python_core::scope::{FileScopeId, ScopeId, ScopeKind};
use ty_python_core::{
    Program, ProgramFile, global_scope, place_table, semantic_index, use_def_map,
};

use super::collection::{PytestTestKind, pytest_test_for_binding};
use super::is_available_definition;
use super::plugins::{PluginScope, SessionPlugins, installed_plugins, session_plugins};
use crate::lexical_name_path::lexical_name_path_for_definition;
use crate::place::definitions::{DefinitionResolution, definitions_for_module_global};
use crate::types::function::{FunctionType, KnownFunction};
use crate::types::infer::{function_known_decorators, infer_definition_types, original_class_type};
use crate::types::signatures::Parameter as SignatureParameter;
use crate::types::{
    ClassBase, ClassLiteral, KnownClass, ProgramEnvironment, Type, definition_expression_type,
    extract_fixed_length_iterable_element_types, may_exist_at_runtime,
};
use crate::{Db, FxIndexMap, FxIndexSet};

/// Resolves pytest fixtures requested by `parameter`.
///
/// This function can be used to resolve either a fixture requested by a test
/// function (`consumer` in context "A" below) or a fixture requested by another
/// fixture (`dependency` in context "B" below):
///
/// ```py
/// import pytest
///
/// def test_consumer(consumer): ...  # A
///
/// @pytest.fixture
/// def dependency(): ...
///
/// @pytest.fixture
/// def consumer(dependency): ...  # B
/// ```
///
/// We search the parameter's class hierarchy, module, enclosing conftest
/// hierarchy, and then the plugins registered for the session: pytest's core
/// plugins, the `pytest11` entry points of installed distributions, and the
/// plugins named by `-p` in the configuration or by `pytest_plugins` (see
/// [`super::plugins`]).
///
/// The resolution implemented here matches what pytest will actually resolve at
/// runtime for context A, but not necessarily for context B. To see why,
/// consider this example:
///
/// ```py
/// import pytest
///
/// def test_consumer(consumer): ...  # A
///
/// class TestOverride:
///     @pytest.fixture
///     def dependency(self): ...
///
///     def test_consumer(self, consumer): ...  # C
///
/// @pytest.fixture
/// def dependency(): ...
///
/// @pytest.fixture
/// def consumer(dependency): ...  # B
/// ```
///
/// There is no single correct answer for the resolution at B in this example.
/// Rather, it depends on the test that requests `consumer`: if it is requested
/// at A then the correct answer is the global `dependency` fixture, but if it
/// is requested at C then the correct answer is `TestOverride.dependency`. We
/// might eventually return all statically reachable definitions of a fixture
/// named `dependency`, but for now we just resolve both A and B with the same
/// approach (a search through lexical scopes). That always resolves that to the
/// global `dependency` fixture at B even though that result is incomplete.
#[salsa::tracked(
    returns(deref),
    heap_size = ruff_memory_usage::heap_size,
)]
pub fn fixture_bindings_for_parameter<'db>(
    db: &'db dyn Db,
    parameter: Definition<'db>,
) -> Box<[FixtureBinding<'db>]> {
    let Some(request) = fixture_request_for_parameter(db, parameter) else {
        return Box::default();
    };

    // pytest creates the special `request` fixture on demand, so there is no decorated fixture
    // declaration to return as a `FixtureBinding`.
    // https://docs.pytest.org/en/stable/reference/reference.html#request
    if request.name == "request" {
        return Box::default();
    }

    // First, resolve bindings from the containing class scope, if any.
    let containing_scope = request.function_definition.scope(db);
    let class_scope = containing_scope
        .node(db)
        .as_class()
        .map(|_| containing_scope.file_scope_id(db));
    if let Some(class_scope) = class_scope {
        let file = parameter.program_file(db);
        let index = semantic_index(db, file);
        for class_ref in std::iter::successors(Some(class_scope), |scope| {
            non_type_parameter_parent(index, *scope)
        })
        .map_while(|scope| index.scope(scope).node().as_class())
        {
            let class_definition = index.expect_single_definition(class_ref);
            let Some(class) = original_class_type(db, class_definition) else {
                return Box::default();
            };
            let bindings = bindings_in_search_scope(db, &request, FixtureSearchScope::Class(class));
            if !bindings.is_empty() {
                return bindings;
            }
        }
    }

    // Second, resolve bindings from the module scope.
    let request_file = parameter.program_file(db);
    let bindings = bindings_in_search_scope(
        db,
        &request,
        FixtureSearchScope::Scope(global_scope(db, request_file)),
    );
    if !bindings.is_empty() {
        return bindings;
    }

    // Third, resolve bindings from the conftest hierarchy.
    for conftest in conftest_files(db, request_file) {
        let bindings = bindings_in_search_scope(
            db,
            &request,
            FixtureSearchScope::Scope(global_scope(db, conftest)),
        );
        if !bindings.is_empty() {
            return bindings;
        }
    }

    // Finally, search the session's plugins, latest registration first.
    for group in session_plugins(db, request_file)
        .first()
        .into_iter()
        .flat_map(SessionPlugins::groups)
    {
        let fixtures =
            fixtures_in_plugin_group(db, &request.name, request.function_definition, group);
        if !fixtures.is_empty() {
            return fixtures
                .into_iter()
                .map(|(fixture, exposures)| FixtureBinding {
                    request: request.parameter_definition,
                    fixture,
                    exposures: exposures.into_boxed_slice(),
                })
                .collect();
        }
    }

    Box::default()
}

/// The fixtures that the plugins of `request_file`'s session provide under `name`.
pub(super) enum PluginFixtures<'db> {
    /// The fixtures of the latest-registered plugins that provide one, which are equally viable.
    Found(Vec<Definition<'db>>),
    /// No plugin provides one, in any session that may run the file.
    Missing,
    /// The session that names the file itself provides none, but one the checker cannot read
    /// (its [`super::plugins::UnreadablePlugin`] says why) or one under a configuration further
    /// out may.
    Undetermined,
}

/// Resolves `name` among the plugins registered for `request_file`'s session.
///
/// `requester` is the function asking for the fixture: a fixture never fulfils its own request.
pub(super) fn plugin_fixtures<'db>(
    db: &'db dyn Db,
    request_file: ProgramFile<'db>,
    name: &Name,
    requester: Definition<'db>,
) -> PluginFixtures<'db> {
    for (index, session) in session_plugins(db, request_file).iter().enumerate() {
        for group in session.groups() {
            // a binding of the name in a plugin registered later shadows the ones before it
            if group
                .iter()
                .any(|plugin| binds_unread_fixture(db, name, plugin.search_scope(db)))
            {
                return PluginFixtures::Undetermined;
            }
            let fixtures = fixtures_in_plugin_group(db, name, requester, group);
            if !fixtures.is_empty() {
                return if index == 0 {
                    PluginFixtures::Found(fixtures.into_keys().collect())
                } else {
                    // a session under a configuration further out provides it
                    PluginFixtures::Undetermined
                };
            }
        }
        if session.unreadable().is_some()
            || session.generates(name)
            || session
                .groups()
                .flatten()
                .any(|plugin| may_provide_any_fixture(db, plugin.search_scope(db)))
        {
            return PluginFixtures::Undetermined;
        }
    }
    PluginFixtures::Missing
}

/// The fixtures a module, or the classes a method is defined in, provide under a name.
pub(super) enum ScopeFixtures<'db> {
    /// The fixtures found, which are equally viable: for classes, those of the innermost class
    /// whose hierarchy provides one.
    Found(Vec<Definition<'db>>),
    /// None does, and none binds the name to anything that may be a fixture.
    Missing,
    /// One may provide a fixture the model does not read.
    Undetermined,
}

/// The classes `definition` is defined in, innermost first: those whose bodies hold it directly or
/// through other class bodies.
pub(super) fn enclosing_classes<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> impl Iterator<Item = Definition<'db>> {
    let index = semantic_index(db, definition.program_file(db));
    std::iter::successors(Some(definition.file_scope(db)), move |scope| {
        non_type_parameter_parent(index, *scope)
    })
    .map_while(move |scope| index.scope(scope).node().as_class())
    .map(move |class| index.expect_single_definition(class))
}

/// Resolves `name` among the classes `requester`, a method, is defined in, as pytest does for a
/// test collected from them: through the hierarchy of each, innermost class first.
pub(super) fn class_fixtures<'db>(
    db: &'db dyn Db,
    requester: Definition<'db>,
    name: &Name,
) -> ScopeFixtures<'db> {
    for class in enclosing_classes(db, requester) {
        let Some(class) = original_class_type(db, class) else {
            return ScopeFixtures::Undetermined;
        };
        let search_scope = FixtureSearchScope::Class(class);
        if binds_unread_fixture(db, name, search_scope) || may_provide_any_fixture(db, search_scope)
        {
            return ScopeFixtures::Undetermined;
        }
        let fixtures = fixtures_in_search_scope(db, name, requester, search_scope);
        if !fixtures.is_empty() {
            return ScopeFixtures::Found(fixtures.into_keys().collect());
        }
    }
    ScopeFixtures::Missing
}

/// Resolves `name` among the fixtures a module, a test module or a `conftest.py`, provides: those
/// it declares and those it imports, each under the name pytest finds it by.
///
/// Pytest takes every attribute of the module that holds a fixture, however it came to hold it, and
/// names the fixture by that attribute unless its decorator names it:
///
/// ```py
/// from helpers import resource  # a fixture named `resource`
/// from helpers import resource as other  # a fixture named `other`
/// from helpers import *  # every public fixture of `helpers`, by its name there
/// ```
///
/// `requester` is the function asking for the fixture, which never fulfils its own request.
pub(super) fn module_fixtures<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: &Name,
    requester: Definition<'db>,
) -> ScopeFixtures<'db> {
    if module_may_bind_fixture(db, file, name.as_str(), requester) {
        return ScopeFixtures::Undetermined;
    }
    let fixtures = fixtures_in_search_scope(
        db,
        name,
        requester,
        FixtureSearchScope::Scope(global_scope(db, file)),
    );
    if fixtures.is_empty() {
        ScopeFixtures::Missing
    } else {
        ScopeFixtures::Found(fixtures.into_keys().collect())
    }
}

/// Returns whether a plugin binds `name` to something that may be a fixture but is not recognized as
/// a declaration of one.
fn binds_unread_fixture<'db>(
    db: &'db dyn Db,
    name: &Name,
    search_scope: FixtureSearchScope<'db>,
) -> bool {
    search_scope.scopes(db).any(|scope| {
        let unread = unread_fixtures(db, scope);
        unread.names.contains(name) || unread.patterns.iter().any(|pattern| pattern.matches(name))
    })
}

/// Returns whether a plugin may provide a fixture of any name, so that one no plugin is found to
/// provide may still exist.
fn may_provide_any_fixture<'db>(db: &'db dyn Db, search_scope: FixtureSearchScope<'db>) -> bool {
    if let FixtureSearchScope::Class(class) = search_scope
        // The attributes of a base that is not statically known could be anything.
        && class.iter_mro(db).any(|base| {
            matches!(base, ClassBase::Dynamic(_))
                || base
                    .into_class()
                    .is_some_and(|base| base.static_class_literal(db).is_none())
        })
    {
        return true;
    }
    search_scope
        .scopes(db)
        .any(|scope| unread_fixtures(db, scope).any_name)
}

/// The fixtures a scope may expose through bindings that are not recognized as declarations.
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct UnreadFixtures {
    /// Whether a fixture's public name is unknown, so that it may be any name.
    any_name: bool,
    /// The bindings that may hold a fixture under their own name.
    names: Box<[Name]>,
    /// The patterns of the fixtures whose names are only known to match one.
    patterns: Box<[NamePattern]>,
}

impl UnreadFixtures {
    /// Returns whether one of the fixtures may be exposed as `name`.
    fn may_expose(&self, name: &str) -> bool {
        self.any_name
            || self.names.iter().any(|exposed| exposed == name)
            || self.patterns.iter().any(|pattern| pattern.matches(name))
    }
}

/// What a binding that is not a recognized fixture declaration may expose.
enum UnreadBinding {
    NotAFixture,
    /// A fixture named by the binding.
    OwnName,
    /// A fixture named by the binding, unless it carries a name of its own.
    AnyName,
}

fn unread_binding<'db>(db: &'db dyn Db, definition: Definition<'db>) -> UnreadBinding {
    let module = parsed_module(db, definition.python_file(db)).load(db);
    match definition.kind(db) {
        // Neither a class nor a module is a fixture object.
        DefinitionKind::Class(_) | DefinitionKind::Import(_) => UnreadBinding::NotAFixture,
        // Nor is a function, unless a decorator makes it one.
        DefinitionKind::Function(function) => {
            let decorators = function_known_decorators(db, definition);
            if function
                .node(&module)
                .decorator_list
                .iter()
                .all(|decorator| {
                    let callee = match &decorator.expression {
                        ast::Expr::Call(call) => call.func.as_ref(),
                        expression => expression,
                    };
                    decorators
                        .expression_type(callee)
                        .is_some_and(|callee| makes_no_fixture(db, definition, callee))
                })
            {
                UnreadBinding::NotAFixture
            } else {
                UnreadBinding::AnyName
            }
        }
        DefinitionKind::Assignment(assignment) => {
            unread_value(db, definition, assignment.value(&module))
        }
        DefinitionKind::AnnotatedAssignment(assignment) => assignment
            .value(&module)
            .map_or(UnreadBinding::NotAFixture, |value| {
                unread_value(db, definition, value)
            }),
        _ => UnreadBinding::OwnName,
    }
}

fn unread_value<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    value: &ast::Expr,
) -> UnreadBinding {
    match value {
        value if value.is_literal_expr() => UnreadBinding::NotAFixture,
        ast::Expr::FString(_)
        | ast::Expr::Dict(_)
        | ast::Expr::List(_)
        | ast::Expr::Set(_)
        | ast::Expr::Tuple(_)
        | ast::Expr::ListComp(_)
        | ast::Expr::SetComp(_)
        | ast::Expr::DictComp(_)
        | ast::Expr::Generator(_)
        | ast::Expr::Lambda(_)
        | ast::Expr::Compare(_) => UnreadBinding::NotAFixture,
        ast::Expr::Call(call) => {
            let mut root = call.func.as_ref();
            let mut attribute = None;
            let root = loop {
                root = match root {
                    ast::Expr::Attribute(node) => {
                        attribute = Some(&node.attr.id);
                        &node.value
                    }
                    // `StashKey[int]()`
                    ast::Expr::Subscript(subscript) => &subscript.value,
                    ast::Expr::Name(root) => break root,
                    _ => return UnreadBinding::AnyName,
                };
            };
            let table = place_table(db, definition.scope(db));
            let is_bound = table
                .symbol_id(&root.id)
                .is_some_and(|symbol| table.symbol(symbol).is_bound());
            if !is_bound && definition.file_scope(db).is_global() {
                // a builtin
                return UnreadBinding::NotAFixture;
            }
            let is_class = end_of_scope_definition(db, definition.program_file(db), &root.id)
                .is_some_and(|root| matches!(root.kind(db), DefinitionKind::Class(_)));
            if is_class
                || imported_value(db, definition, root, attribute)
                    .is_some_and(|callee| makes_no_fixture(db, definition, callee))
            {
                UnreadBinding::NotAFixture
            } else {
                UnreadBinding::AnyName
            }
        }
        _ => UnreadBinding::OwnName,
    }
}

/// Returns whether calling `callee` cannot make a fixture, because it comes from the standard
/// library, from pluggy, or is an object of pytest's other than the fixture decorator.
fn makes_no_fixture<'db>(db: &'db dyn Db, definition: Definition<'db>, callee: Type<'db>) -> bool {
    let file = match callee {
        Type::FunctionLiteral(function) => {
            if function
                .known(db)
                .is_some_and(KnownFunction::declares_pytest_fixture)
            {
                return false;
            }
            function.program_file(db)
        }
        Type::ClassLiteral(class) => class.program_file(db),
        Type::NominalInstance(instance) => {
            let environment = ProgramEnvironment::from_definition(definition);
            instance
                .class(db, &environment)
                .class_literal(db)
                .program_file(db)
        }
        // a call through a module reaches anything the module binds, and pytest's bind the fixture
        // decorator
        Type::ModuleLiteral(module) => {
            let module = module.module(db);
            return module.name(db).first_component() == "pluggy"
                || module
                    .search_path(db)
                    .is_some_and(SearchPath::is_standard_library);
        }
        _ => return false,
    };
    let Some(module) = file_to_module(db, file.resolver_file(db)) else {
        return false;
    };
    module
        .search_path(db)
        .is_some_and(SearchPath::is_standard_library)
        || matches!(module.name(db).first_component(), "pluggy" | "_pytest")
}

/// Returns whether a star import among module-level statements does not resolve.
pub(super) fn has_unresolved_star_import(
    db: &dyn Db,
    file: ProgramFile<'_>,
    body: &[ast::Stmt],
) -> bool {
    struct StarImports<'a> {
        unresolved: bool,
        resolves: &'a dyn Fn(&ast::StmtImportFrom) -> bool,
    }

    impl<'ast> StatementVisitor<'ast> for StarImports<'_> {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            match statement {
                ast::Stmt::FunctionDef(_) | ast::Stmt::ClassDef(_) => {}
                ast::Stmt::ImportFrom(import) => {
                    self.unresolved |= import.names.iter().any(|alias| &alias.name == "*")
                        && !(self.resolves)(import);
                }
                statement => walk_stmt(self, statement),
            }
        }
    }

    let importing_file = ImportingFile::File(file.file(db), file.resolver_environment(db));
    let resolves = |import: &ast::StmtImportFrom| {
        ModuleName::from_import_statement(db, importing_file, import)
            .is_ok_and(|name| resolve_module(db, importing_file, &name).is_some())
    };
    let mut visitor = StarImports {
        unresolved: false,
        resolves: &resolves,
    };
    visitor.visit_body(body);
    visitor.unresolved
}

/// The bindings of a module's scope that expose a fixture as `name`, with only the exposures that
/// may exist at runtime.
///
/// Answering infers each such fixture, and under inferred signatures a fixture's body asks which
/// fixture its parameters resolve to, so fixtures of one module that request each other meet in a
/// cycle. No fixtures is the right thing to start that fixpoint from: a fixture whose own signature
/// is still being computed cannot yet say what it provides.
#[allow(
    clippy::needless_pass_by_value,
    reason = "Salsa requires owned query keys, and lint expectations cannot observe diagnostics from the generated function"
)]
#[salsa::tracked(
    returns(deref),
    cycle_initial = |_, _, _, _, _| Box::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn module_fixture_candidates<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    name: Name,
) -> Box<[FixtureNameCandidate<'db>]> {
    fixture_name_candidates(db, scope)
        .iter()
        .filter_map(|candidate| {
            let exposures: Box<[FixtureExposure<'db>]> = candidate
                .exposures
                .iter()
                .filter(|exposure| {
                    exposure.name == name && exposure_may_exist_at_runtime(db, exposure)
                })
                .cloned()
                .collect();
            (!exposures.is_empty()).then(|| FixtureNameCandidate {
                name: candidate.name.clone(),
                exposures,
            })
        })
        .collect()
}

/// Returns whether a module, a test module or a `conftest.py`, may bind a fixture called `name` in a
/// way the model does not read: other than by declaring one, or importing one from where it is
/// declared. `requester`, the function asking for the fixture, never fulfils its own request.
pub(super) fn module_may_bind_fixture<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: &str,
    requester: Definition<'db>,
) -> bool {
    let symbol_name = Name::new(name);
    let scope = global_scope(db, file);
    let table = place_table(db, scope);
    let binds_name = table.symbol_id(name).is_some_and(|symbol| {
        let bindings = use_def_map(db, scope).end_of_scope_symbol_bindings(symbol);
        bindings
            .filter_map(|binding| binding.binding.definition())
            .filter(|definition| {
                *definition != requester && !is_type_checking_only(db, *definition)
            })
            .filter(|definition| {
                exposures_contributed_by_definition(db, *definition, &symbol_name).is_empty()
            })
            .any(|definition| {
                let module = parsed_module(db, definition.python_file(db)).load(db);
                match definition.kind(db) {
                    DefinitionKind::Class(_) | DefinitionKind::Import(_) => false,
                    DefinitionKind::Function(function) => {
                        !function.node(&module).decorator_list.is_empty()
                    }
                    _ => true,
                }
            })
    });
    binds_name || fixtures_declared_in_functions(db, file).may_expose(name) || {
        let module = parsed_module(db, file.python_file(db)).load(db);
        has_unresolved_star_import(db, file, module.suite())
    }
}

/// Finds the fixtures declared in the functions of a module, which a call of those functions may
/// make attributes of the module without binding any name to them in its scope:
///
/// ```py
/// def _make_runner(scope):
///     @pytest.fixture(scope=scope, name=f"_{scope}_runner")
///     def runner(): ...
///
///     return runner
///
/// for scope in ("function", "session"):
///     globals()[f"_{scope}_runner"] = _make_runner(scope)
/// ```
///
/// Each may be exposed under the name it is given. One given no name may be exposed under any:
/// pytest names a fixture by the attribute that holds it unless its decorator names it. Whether
/// anything ever binds the fixture is not asked.
#[salsa::tracked(
    returns(ref),
    heap_size = ruff_memory_usage::heap_size,
)]
fn fixtures_declared_in_functions<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> UnreadFixtures {
    struct Declarations<'db, 'index> {
        db: &'db dyn Db,
        index: &'index ty_python_core::SemanticIndex<'db>,
        in_function: bool,
        any_name: bool,
        names: Vec<Name>,
        patterns: Vec<NamePattern>,
    }

    impl<'db> Declarations<'db, '_> {
        fn declares(&mut self, definition: Option<Definition<'db>>) {
            let Some(declaration) =
                definition.and_then(|definition| fixture_declaration(self.db, definition).as_ref())
            else {
                return;
            };
            match &declaration.name {
                FixtureName::Default | FixtureName::Unknown => self.any_name = true,
                FixtureName::Explicit { name, .. } => {
                    if !self.names.contains(name) {
                        self.names.push(name.clone());
                    }
                }
                FixtureName::Pattern(pattern) => {
                    if !self.patterns.contains(pattern) {
                        self.patterns.push(pattern.clone());
                    }
                }
            }
        }
    }

    impl<'ast> StatementVisitor<'ast> for Declarations<'_, '_> {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            match statement {
                ast::Stmt::FunctionDef(function) => {
                    if self.in_function && !function.decorator_list.is_empty() {
                        self.declares(self.index.try_definition(function));
                    }
                    let in_function = std::mem::replace(&mut self.in_function, true);
                    self.visit_body(&function.body);
                    self.in_function = in_function;
                }
                ast::Stmt::Assign(assignment) if self.in_function => {
                    for target in &assignment.targets {
                        if let ast::Expr::Name(target) = target {
                            self.declares(self.index.try_definition(target));
                        }
                    }
                }
                statement => walk_stmt(self, statement),
            }
        }
    }

    let module = parsed_module(db, file.python_file(db)).load(db);
    let mut declarations = Declarations {
        db,
        index: semantic_index(db, file),
        in_function: false,
        any_name: false,
        names: Vec::new(),
        patterns: Vec::new(),
    };
    declarations.visit_body(module.suite());
    UnreadFixtures {
        any_name: declarations.any_name,
        names: declarations.names.into_boxed_slice(),
        patterns: declarations.patterns.into_boxed_slice(),
    }
}

/// Finds the bindings of `scope` that may hold a fixture the model does not read.
///
/// Pytest takes every attribute holding a fixture object as a fixture, however the object was
/// made. The binding's name is the fixture's name unless the object carries another:
///
/// ```py
/// resource = make_fixture()  # may be a fixture named `resource`
///
/// @make_fixture
/// def other(): ...  # may be a fixture named `other`
///
/// @pytest.fixture(name=compute_name())
/// def implementation(): ...  # a fixture of some name
///
/// @pytest.fixture(name=f"_{scope}_runner")
/// def runner(): ...  # a fixture of a name that starts with `_` and ends with `_runner`
/// ```
///
/// A module may also hold a fixture declared in one of its functions: see
/// [`fixtures_declared_in_functions`].
///
/// This is decided by the kind of definition, inferring nothing but decorators and imports: see
/// [`exposure_may_exist_at_runtime`].
#[salsa::tracked(
    returns(ref),
    heap_size = ruff_memory_usage::heap_size,
)]
fn unread_fixtures<'db>(db: &'db dyn Db, scope: ScopeId<'db>) -> UnreadFixtures {
    let table = place_table(db, scope);
    let mut any_name = false;
    let mut names = Vec::new();
    let mut patterns = Vec::new();

    for (symbol_id, bindings) in use_def_map(db, scope).all_end_of_scope_symbol_bindings() {
        let name = table.symbol(symbol_id).name();
        let resolution = DefinitionResolution::from_bindings(db, bindings);
        for definition in resolution.definitions().iter().copied() {
            // pytest never sees what only a type checker runs
            if is_type_checking_only(db, definition) {
                continue;
            }
            match fixture_declaration(db, definition)
                .as_ref()
                .map(|declaration| &declaration.name)
            {
                Some(FixtureName::Unknown) => {
                    any_name = true;
                    continue;
                }
                Some(FixtureName::Pattern(pattern)) => {
                    if !patterns.contains(pattern) {
                        patterns.push(pattern.clone());
                    }
                    continue;
                }
                _ => {}
            }
            if !exposures_contributed_by_definition(db, definition, name).is_empty() {
                continue;
            }
            match unread_binding(db, definition) {
                UnreadBinding::NotAFixture => {}
                UnreadBinding::OwnName => names.push(name.clone()),
                UnreadBinding::AnyName => {
                    tracing::debug!(
                        "`{name}` in `{}` may be a pytest fixture of any name",
                        definition.file(db).path(db)
                    );
                    any_name = true;
                    names.push(name.clone());
                }
            }
        }
    }

    if let Some(module) = scope
        .node(db)
        .scope_kind()
        .is_module()
        .then(|| parsed_module(db, scope.program_file(db).python_file(db)).load(db))
    {
        // An unresolved star import may bind any name.
        any_name |= has_unresolved_star_import(db, scope.program_file(db), module.suite());

        let declared = fixtures_declared_in_functions(db, scope.program_file(db));
        any_name |= declared.any_name;
        for name in &declared.names {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        for pattern in &declared.patterns {
            if !patterns.contains(pattern) {
                patterns.push(pattern.clone());
            }
        }
    }

    UnreadFixtures {
        any_name,
        names: names.into_boxed_slice(),
        patterns: patterns.into_boxed_slice(),
    }
}

/// Resolves `name` among a group of plugins registered in an unknown order relative to each other,
/// so that every match is equally viable.
fn fixtures_in_plugin_group<'db>(
    db: &'db dyn Db,
    name: &Name,
    requester: Definition<'db>,
    group: &[PluginScope<'db>],
) -> FxIndexMap<Definition<'db>, Vec<FixtureExposure<'db>>> {
    let mut fixtures: FxIndexMap<Definition<'db>, Vec<FixtureExposure<'db>>> =
        FxIndexMap::default();
    for plugin in group {
        let search_scope = plugin.search_scope(db);
        for (fixture, exposures) in fixtures_in_search_scope(db, name, requester, search_scope) {
            let merged = fixtures.entry(fixture).or_default();
            for exposure in exposures {
                if !merged.contains(&exposure) {
                    merged.push(exposure);
                }
            }
        }
    }
    fixtures
}

/// A pytest fixture request and the fixture selected by static fixture lookup.
#[derive(Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub struct FixtureBinding<'db> {
    request: Definition<'db>,
    fixture: Definition<'db>,
    exposures: Box<[FixtureExposure<'db>]>,
}

impl<'db> FixtureBinding<'db> {
    /// Returns the decorated function that declares the fixture.
    pub fn fixture(&self) -> Definition<'db> {
        self.fixture
    }

    /// Returns the equally viable exposures through which the request reaches the fixture.
    pub fn exposures(&self) -> &[FixtureExposure<'db>] {
        &self.exposures
    }
}

/// Returns the available pytest fixture exposures contributed by `definition`.
///
/// A decorated function contributes an exposure directly:
///
/// ```python
/// # fixtures.py
/// import pytest
///
/// @pytest.fixture
/// def resource(): ...
/// ```
///
/// Querying the definition of `resource` returns one exposure, schematically:
///
/// ```text
/// FixtureExposure {
///     name: "resource",
///     local_binding: Definition(fixtures.resource),
///     fixture: Definition(fixtures.resource),
///     source_binding: None,
/// }
/// ```
///
/// An import contributes the exposures reachable through that import:
///
/// ```python
/// # fixtures.py
/// import pytest
///
/// @pytest.fixture
/// def resource(): ...
///
/// # plugin.py
/// from fixtures import resource as helper
/// ```
///
/// Querying the import definition of `helper` returns:
///
/// ```text
/// FixtureExposure {
///     name: "helper",
///     local_binding: Definition(plugin.helper),
///     fixture: Definition(fixtures.resource),
///     source_binding: Some(Definition(fixtures.resource)),
/// }
/// ```
pub fn fixture_exposures_for_definition<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Vec<FixtureExposure<'db>> {
    let index = semantic_index(db, definition.program_file(db));
    let definition_scope = definition.file_scope(db);
    if !is_available_fixture_search_scope(db, index, definition_scope)
        || !is_available_definition(db, definition)
    {
        return Vec::new();
    }

    let Some(symbol) = definition.place(db).as_symbol() else {
        return Vec::new();
    };
    let name = place_table(db, definition.scope(db)).symbol(symbol).name();

    let mut exposures = exposures_contributed_by_definition(db, definition, name);
    exposures.retain(|exposure| exposure_may_exist_at_runtime(db, exposure));
    exposures
}

/// Returns every plugin module registered for the sessions that may run `request_file`: the
/// installed plugins [`pytest_global_plugin_files`] lists, the plugins named by `-p` in the
/// configuration, and those the `pytest_plugins` of its conftests, of `request_file` itself and
/// of every plugin they name register in turn (see the `plugins` module).
///
/// A plugin registered this way can live outside the project, and its fixtures can request any
/// fixture the session provides.
pub fn pytest_registered_plugin_files<'db>(
    db: &'db dyn Db,
    request_file: ProgramFile<'db>,
) -> Vec<ProgramFile<'db>> {
    session_plugins(db, request_file)
        .iter()
        .flat_map(|session| session.files(db))
        .collect::<FxIndexSet<_>>()
        .into_iter()
        .collect()
}

/// Returns every installed pytest plugin module in registration order: the core plugins and the
/// plugins of the `pytest11` entry points, whatever a project's configuration blocks.
pub fn pytest_global_plugin_files<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> Vec<ProgramFile<'db>> {
    let mut files: Vec<_> = installed_plugins(db, program).files(db).collect();
    files.reverse();
    files
        .into_iter()
        .collect::<FxIndexSet<_>>()
        .into_iter()
        .collect()
}

/// An eligible fixture parameter and the context needed to resolve its request.
#[derive(Debug)]
struct FixtureRequest<'db> {
    parameter_definition: Definition<'db>,
    function_definition: Definition<'db>,
    name: Name,
}

/// Function-level information shared by all possible fixture requests in a signature.
struct FixtureRequestContext<'db, 'ast> {
    function_definition: Definition<'db>,
    function_type: FunctionType<'db>,
    function: &'ast ast::StmtFunctionDef,
    module: &'ast ParsedModuleRef,
    index: &'db ty_python_core::SemanticIndex<'db>,
    class_scope: Option<FileScopeId>,
    is_fixture_dependency: bool,
    mock_patch_count: usize,
}

impl<'db, 'ast> FixtureRequestContext<'db, 'ast> {
    /// Constructs a new context representing a function that can receive fixtures
    /// through one or more parameters.
    fn new(
        db: &'db dyn Db,
        function_ref: &'db AstNodeRef<ast::StmtFunctionDef>,
        class_scope: Option<FileScopeId>,
        module: &'ast ParsedModuleRef,
        index: &'db ty_python_core::SemanticIndex<'db>,
    ) -> Option<Self> {
        let function_definition = index.expect_single_definition(function_ref);
        let function = function_ref.node(module);

        // Parameters on fixture declarations request their values from other fixtures:
        //
        // ```py
        // @pytest.fixture
        // def database(): ...
        //
        // @pytest.fixture
        // def service(database): ...  # `database` is a fixture request.
        // ```
        let is_fixture_dependency = !function.decorator_list.is_empty()
            && fixture_declaration(db, function_definition).is_some();

        // Pytest collects `unittest.TestCase` methods but does not inject fixtures into them.
        // https://docs.pytest.org/en/9.0.x/how-to/unittest.html#pytest-features-in-unittest-testcase-subclasses
        if !is_fixture_dependency
            && pytest_test_for_binding(db, function_definition)
                .is_none_or(|test| test.kind() != PytestTestKind::Pytest)
        {
            return None;
        }

        let function_type =
            infer_definition_types(db, function_definition).function_type(function_definition)?;

        Some(Self {
            function_definition,
            function_type,
            function,
            module,
            index,
            class_scope,
            is_fixture_dependency,
            mock_patch_count: mock_patch_count(db, function_definition, function),
        })
    }

    /// Classifies the nearest non-type-parameter parent of a fixture-request function.
    fn parent_scope(
        index: &ty_python_core::SemanticIndex<'db>,
        function_scope: FileScopeId,
    ) -> Option<FixtureRequestParentScope> {
        let parent_scope = non_type_parameter_parent(index, function_scope)?;
        match index.scope(parent_scope).kind() {
            ScopeKind::Module => Some(FixtureRequestParentScope::Module),
            ScopeKind::Class => Some(FixtureRequestParentScope::Class(parent_scope)),
            _ => None,
        }
    }

    /// Returns the fixture request represented by `definition`, if it is eligible for injection.
    fn fixture_request_for_parameter(
        &self,
        db: &'db dyn Db,
        definition: Definition<'db>,
    ) -> Option<FixtureRequest<'db>> {
        let signature_parameters = self
            .function_type
            .last_definition_signature(db)
            .parameters();
        let parameter = signature_parameters
            .iter()
            .find(|parameter| parameter.definition() == Some(definition))?;
        let parameter_name = parameter.keyword_name()?;

        // Match pytest's logic for only injecting fixtures for required
        // parameters and by keyword:
        // https://docs.pytest.org/en/9.0.x/how-to/fixtures.html#requesting-fixtures
        // https://github.com/pytest-dev/pytest/blob/9.0.1/src/_pytest/compat.py#L145-L153
        if parameter.has_default() {
            return None;
        }

        if self.function_type.has_implicit_receiver(db)
            && signature_parameters
                .get_positional(0)
                .is_some_and(|parameter| parameter.definition() == Some(definition))
        {
            return None;
        }

        if self.is_mock_patch_parameter(db, definition) {
            return None;
        }

        if !self.is_fixture_dependency && self.directly_parametrized(db, parameter_name.as_str()) {
            return None;
        }

        Some(FixtureRequest {
            parameter_definition: definition,
            function_definition: self.function_definition,
            name: parameter_name.clone(),
        })
    }

    /// Returns whether `parameter` is supplied by `unittest.mock.patch`.
    fn is_mock_patch_parameter(
        &self,
        db: &'db dyn Db,
        parameter_definition: Definition<'db>,
    ) -> bool {
        if self.mock_patch_count == 0 {
            return false;
        }

        let signature = self.function_type.last_definition_signature(db);
        let parameters = signature.parameters();
        let is_source_keyword_parameter = |parameter: &SignatureParameter<'db>| {
            parameter.keyword_name().is_some()
                // ty applies PEP 484's legacy positional-only convention to leading `__name`
                // parameters, but Python and pytest still inspect them as positional-or-keyword.
                || (self.function.parameters.posonlyargs.is_empty()
                    && parameter.is_positional_only())
        };
        let skips_receiver = self.function_type.has_implicit_receiver(db)
            && parameters
                .get_positional(0)
                .is_some_and(is_source_keyword_parameter);

        parameters
            .iter()
            .filter(|parameter| is_source_keyword_parameter(parameter) && !parameter.has_default())
            .skip(usize::from(skips_receiver))
            .take(self.mock_patch_count)
            .any(|candidate| candidate.definition() == Some(parameter_definition))
    }

    /// Returns whether static parametrization on the function or an enclosing class prevents this
    /// fixture request.
    fn directly_parametrized(&self, db: &'db dyn Db, parameter_name: &str) -> bool {
        if !self.function.decorator_list.is_empty() {
            let decorators = function_known_decorators(db, self.function_definition);
            if self.function.decorator_list.iter().any(|decorator| {
                mark_excludes_fixture(
                    db,
                    self.function_definition,
                    &decorator.expression,
                    parameter_name,
                    |expression| decorators.expression_type(expression),
                )
            }) {
                return true;
            }
        }

        std::iter::successors(self.class_scope, |class_scope| {
            let parent = non_type_parameter_parent(self.index, *class_scope)?;
            (self.index.scope(parent).kind() == ScopeKind::Class).then_some(parent)
        })
        .any(|class_scope| {
            let class_ref = self.index.scope(class_scope).node().expect_class();
            let definition = self.index.expect_single_definition(class_ref);
            class_ref
                .node(self.module)
                .decorator_list
                .iter()
                .any(|decorator| {
                    mark_excludes_fixture(
                        db,
                        definition,
                        &decorator.expression,
                        parameter_name,
                        |expression| Some(definition_expression_type(db, definition, expression)),
                    )
                })
        })
    }
}

enum FixtureRequestParentScope {
    Module,
    Class(FileScopeId),
}

impl FixtureRequestParentScope {
    fn class_scope(self) -> Option<FileScopeId> {
        match self {
            Self::Module => None,
            Self::Class(scope) => Some(scope),
        }
    }
}

/// Returns the fixture request represented by `definition`, if it is eligible for injection.
fn fixture_request_for_parameter<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<FixtureRequest<'db>> {
    let DefinitionKind::Parameter(ParameterDefinitionNodeKind::Parameter(_, _)) =
        definition.kind(db)
    else {
        return None;
    };

    let file = definition.program_file(db);
    let index = semantic_index(db, file);
    let function_scope = definition.scope(db).file_scope_id(db);
    let function_ref = index.scope(function_scope).node().as_function()?;
    let class_scope = FixtureRequestContext::parent_scope(index, function_scope)?.class_scope();
    let module = parsed_module(db, file.python_file(db)).load(db);
    let context = FixtureRequestContext::new(db, function_ref, class_scope, &module, index)?;

    context.fixture_request_for_parameter(db, definition)
}

/// Returns the number of parameters supplied by `unittest.mock.patch`.
fn mock_patch_count<'db>(
    db: &'db dyn Db,
    function_definition: Definition<'db>,
    function: &ast::StmtFunctionDef,
) -> usize {
    if function.decorator_list.is_empty() {
        return 0;
    }

    let decorators = function_known_decorators(db, function_definition);
    function
        .decorator_list
        .iter()
        .filter(|decorator| {
            let Some(call) = decorator.expression.as_call_expr() else {
                return false;
            };
            let new_position = if is_known_class_instance(
                db,
                function_definition,
                decorators.expression_type(&call.func),
                "_patcher",
                &[KnownModule::UnittestMock],
            ) {
                1
            } else if let Some(attribute) = call.func.as_attribute_expr()
                && attribute.attr.as_str() == "object"
                && is_known_class_instance(
                    db,
                    function_definition,
                    decorators.expression_type(&attribute.value),
                    "_patcher",
                    &[KnownModule::UnittestMock],
                )
            {
                2
            } else {
                return false;
            };

            call.arguments
                .find_argument_value("new", new_position)
                .is_none_or(|new| {
                    // Typeshed exposes `DEFAULT` as `Any`, so any dynamic value may enable
                    // positional injection.
                    matches!(decorators.expression_type(new), Some(Type::Dynamic(_)))
                })
        })
        .count()
}

/// A decorated fixture function.
#[derive(Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct FixtureDeclaration<'db> {
    // The definition for the fixture function.
    definition: Definition<'db>,
    // The way in which the fixture exposes a name.
    name: FixtureName,
    // Whether pytest-asyncio's `fixture` declares it, which has pytest-asyncio run it in every
    // mode.
    for_asyncio: bool,
}

impl FixtureDeclaration<'_> {
    /// Returns whether pytest-asyncio's `fixture` declares it, which has pytest-asyncio run it in
    /// every mode.
    pub(super) fn is_for_asyncio(&self) -> bool {
        self.for_asyncio
    }
}

/// A fixture made available through one Python binding.
///
/// For example, consider a fixture re-exported through two aliases:
///
/// ```python
/// # fixtures.py
/// import pytest
///
/// @pytest.fixture
/// def resource(): ...  # fixture
///
/// # reexports.py
/// from fixtures import resource as helper  # source_binding
///
/// # plugin.py
/// from reexports import helper as test_resource  # local_binding; name = "test_resource"
/// ```
///
/// The exposure contributed by `test_resource` points to `helper` as its immediate source and to
/// `resource` as the canonical fixture declaration.
#[derive(Debug, Clone, Eq, Hash, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub struct FixtureExposure<'db> {
    /// The name used to request this fixture (`"test_resource"` in the example above).
    name: Name,
    /// The local Python binding that exposes the fixture (`test_resource` in the example above).
    local_binding: Definition<'db>,
    /// The decorated function that declares the fixture (`resource` in the example above).
    fixture: Definition<'db>,
    /// The immediately preceding binding (`helper` in the example above), if any.
    ///
    /// This is `None` for a direct fixture declaration. For a stub backed by a runtime
    /// implementation, it is also `None` so the two definitions have separate reference families.
    source_binding: Option<Definition<'db>>,
}

impl<'db> FixtureExposure<'db> {
    /// Exposes a declaration under its explicit fixture name or local Python binding name.
    fn new(
        symbol_name: &Name,
        local_binding: Definition<'db>,
        declaration: &FixtureDeclaration<'db>,
        source_binding: Option<Definition<'db>>,
    ) -> Option<Self> {
        let name = match &declaration.name {
            FixtureName::Default => symbol_name.clone(),
            FixtureName::Explicit { name, .. } => name.clone(),
            FixtureName::Unknown | FixtureName::Pattern(_) => return None,
        };
        Some(Self {
            name,
            local_binding,
            fixture: declaration.definition,
            source_binding,
        })
    }

    /// Returns the public name that pytest uses to request this exposure.
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// Returns the local Python binding through which this fixture is exposed.
    pub fn local_binding(&self) -> Definition<'db> {
        self.local_binding
    }

    /// Returns the decorated function that declares the fixture.
    pub fn fixture(&self) -> Definition<'db> {
        self.fixture
    }

    /// Returns the binding from which this exposure was imported, if any.
    pub fn source_binding(&self) -> Option<Definition<'db>> {
        self.source_binding
    }

    /// Returns the binding or decorator from which this exposure gets its public name.
    pub fn name_source(&self, db: &'db dyn Db) -> FixtureNameSource<'db> {
        let Some(declaration) = fixture_declaration(db, self.fixture) else {
            return FixtureNameSource::Binding(self.local_binding);
        };

        match &declaration.name {
            FixtureName::Explicit { range, .. } => FixtureNameSource::Explicit {
                fixture: self.fixture,
                declaration: range.map(|range| FileRange::new(self.fixture.file(db), range)),
            },
            FixtureName::Default | FixtureName::Unknown | FixtureName::Pattern(_) => {
                FixtureNameSource::Binding(self.local_binding)
            }
        }
    }
}

/// The source from which a fixture obtains its public name.
#[derive(Debug, Clone, Copy, Eq, Hash, PartialEq)]
pub enum FixtureNameSource<'db> {
    /// The Python binding that supplies the fixture name.
    Binding(Definition<'db>),
    /// An explicit fixture name supplied by the decorated function.
    Explicit {
        /// The decorated function that declares the fixture.
        fixture: Definition<'db>,
        /// The fixture-name literal's file and content range when it is one string literal.
        declaration: Option<FileRange>,
    },
}

/// A possible fixture name and the exposures it contributes to a fixture search scope.
///
/// Bound names in class scopes are retained even without fixture exposures because they can
/// shadow fixtures inherited from another class in the searched class's MRO.
#[derive(Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct FixtureNameCandidate<'db> {
    name: Name,
    exposures: Box<[FixtureExposure<'db>]>,
}

/// How a fixture decorator determines the fixture's public name.
#[derive(Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
enum FixtureName {
    /// Uses the Python binding name at the exposure site.
    Default,
    /// Uses a statically known explicit name.
    Explicit {
        name: Name,
        range: Option<TextRange>,
    },
    /// A public name that ty knows only to match a pattern, such as the one of
    /// `name=f"_{scope}_scoped_runner"`.
    Pattern(NamePattern),
    /// Represents a public name that ty cannot determine statically, such as a
    /// dynamically-typed expression or a non-literal `str`.
    Unknown,
}

/// The names an f-string with literal text may evaluate to: its pieces of literal text in order,
/// with any text at all between each two of them.
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize)]
pub(super) struct NamePattern {
    /// At least two pieces, one more than the replacement fields that separate them.
    pieces: Box<[Box<str>]>,
}

impl NamePattern {
    pub(super) fn matches(&self, name: &str) -> bool {
        let Some((first, rest)) = self.pieces.split_first() else {
            return false;
        };
        let Some((last, middle)) = rest.split_last() else {
            return false;
        };
        let Some(mut name) = name
            .strip_prefix(&**first)
            .and_then(|name| name.strip_suffix(&**last))
        else {
            return false;
        };
        for piece in middle {
            let Some(start) = name.find(&**piece) else {
                return false;
            };
            name = &name[start + piece.len()..];
        }
        true
    }
}

/// Classifies a fixture name an f-string spells.
///
/// A replacement field may produce any text, even none, so an f-string with no literal text may
/// be empty, which gives the fixture the name of its binding, or anything else.
fn f_string_fixture_name(f_string: &ast::ExprFString) -> FixtureName {
    let mut pieces = Vec::new();
    let mut piece = String::new();
    for part in &f_string.value {
        match part {
            ast::FStringPartRef::Literal(literal) => piece.push_str(&literal.value),
            ast::FStringPartRef::FString(f_string) => {
                for element in &f_string.elements {
                    match element {
                        ast::InterpolatedStringElement::Literal(literal) => {
                            piece.push_str(&literal.value);
                        }
                        ast::InterpolatedStringElement::Interpolation(_) => {
                            pieces.push(std::mem::take(&mut piece));
                        }
                    }
                }
            }
        }
    }
    pieces.push(piece);
    match pieces.as_slice() {
        [name] if name.is_empty() => FixtureName::Default,
        [name] => FixtureName::Explicit {
            name: Name::new(name),
            range: None,
        },
        pieces if pieces.iter().all(String::is_empty) => FixtureName::Unknown,
        pieces => FixtureName::Pattern(NamePattern {
            pieces: pieces
                .iter()
                .map(|piece| Box::from(piece.as_str()))
                .collect(),
        }),
    }
}

/// Returns whether `scope` and each enclosing class remain available from their parent scopes.
fn is_available_fixture_search_scope<'db>(
    db: &'db dyn Db,
    index: &ty_python_core::SemanticIndex<'db>,
    scope: FileScopeId,
) -> bool {
    match index.scope(scope).kind() {
        ScopeKind::Module => true,
        ScopeKind::Class => non_type_parameter_parent(index, scope).is_some_and(|parent| {
            if !is_available_fixture_search_scope(db, index, parent) {
                return false;
            }

            let class_ref = index.scope(scope).node().expect_class();
            let definition = index.expect_single_definition(class_ref);
            is_available_definition(db, definition)
        }),
        _ => false,
    }
}

/// A class hierarchy or scope searched when resolving a fixture request.
#[derive(Clone, Copy)]
enum FixtureSearchScope<'db> {
    /// Searches a class and its statically known ancestors.
    Class(ClassLiteral<'db>),
    /// Searches a single scope.
    Scope(ScopeId<'db>),
}

impl<'db> PluginScope<'db> {
    fn search_scope(self, db: &'db dyn Db) -> FixtureSearchScope<'db> {
        match self {
            PluginScope::Module(file) => FixtureSearchScope::Scope(global_scope(db, file)),
            PluginScope::Class(class) => FixtureSearchScope::Class(class),
        }
    }
}

impl<'db> FixtureSearchScope<'db> {
    /// Returns the scopes searched, in order.
    fn scopes(self, db: &'db dyn Db) -> impl Iterator<Item = ScopeId<'db>> {
        match self {
            FixtureSearchScope::Class(class) => Either::Left(
                class
                    .iter_mro(db)
                    .filter_map(ClassBase::into_class)
                    .filter(|ancestor| !ancestor.is_object(db))
                    .filter_map(|ancestor| ancestor.static_class_literal(db))
                    .map(|(ancestor, _)| ancestor.body_scope(db)),
            ),
            FixtureSearchScope::Scope(scope) => Either::Right(std::iter::once(scope)),
        }
    }
}

/// Returns the names that may participate in fixture lookup for one fixture search scope.
///
/// Separating this summary from request resolution lets Salsa reuse scope-specific fixture
/// discovery across parameters.
#[salsa::tracked(
    returns(deref),
    heap_size = ruff_memory_usage::heap_size,
)]
fn fixture_name_candidates<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
) -> Box<[FixtureNameCandidate<'db>]> {
    let is_class_scope = scope.node(db).scope_kind() == ScopeKind::Class;
    let table = place_table(db, scope);
    let mut name_candidates = Vec::new();

    for (symbol_id, bindings) in use_def_map(db, scope).all_end_of_scope_symbol_bindings() {
        let symbol = table.symbol(symbol_id);
        let name = symbol.name();
        let resolution = DefinitionResolution::from_bindings(db, bindings);
        let exposures =
            fixture_exposures_from_symbol_definitions(db, name, resolution.definitions());

        // Reject names that neither expose a fixture nor bind a runtime class attribute that
        // can shadow an inherited fixture.
        if exposures.is_empty()
            && !(is_class_scope
                && symbol.is_bound()
                && class_attribute_exists_at_runtime(db, resolution.definitions()))
        {
            continue;
        }
        name_candidates.push(FixtureNameCandidate {
            name: name.clone(),
            exposures: exposures.into_boxed_slice(),
        });
    }

    name_candidates.into_boxed_slice()
}

/// Returns fixture exposures reachable from the resolved definitions for one symbol.
fn fixture_exposures_from_symbol_definitions<'db>(
    db: &'db dyn Db,
    name: &Name,
    definitions: &[Definition<'db>],
) -> Vec<FixtureExposure<'db>> {
    let mut exposures = FxIndexSet::default();

    for definition in definitions.iter().copied() {
        exposures.extend(exposures_contributed_by_definition(db, definition, name));
    }

    exposures.into_iter().collect()
}

/// Returns whether a class attribute has any reachable runtime binding.
fn class_attribute_exists_at_runtime<'db>(
    db: &'db dyn Db,
    definitions: &[Definition<'db>],
) -> bool {
    definitions
        .iter()
        .any(|definition| may_exist_at_runtime(db, *definition))
}

/// Resolves a request against the fixture exposures in `search_scope`.
fn bindings_in_search_scope<'db>(
    db: &'db dyn Db,
    request: &FixtureRequest<'db>,
    search_scope: FixtureSearchScope<'db>,
) -> Box<[FixtureBinding<'db>]> {
    fixtures_in_search_scope(db, &request.name, request.function_definition, search_scope)
        .into_iter()
        .map(|(fixture, exposures)| FixtureBinding {
            request: request.parameter_definition,
            fixture,
            exposures: exposures.into_boxed_slice(),
        })
        .collect()
}

/// Finds the fixtures exposed as `name` in `search_scope`, with the exposures through which each
/// is found. `requester` is the function asking for the fixture, which never fulfils its own
/// request.
fn fixtures_in_search_scope<'db>(
    db: &'db dyn Db,
    name: &Name,
    requester: Definition<'db>,
    search_scope: FixtureSearchScope<'db>,
) -> FxIndexMap<Definition<'db>, Vec<FixtureExposure<'db>>> {
    match search_scope {
        FixtureSearchScope::Scope(scope) if scope.node(db).scope_kind().is_module() => {
            select_fixtures(
                name,
                requester,
                std::iter::once(module_fixture_candidates(db, scope, name.clone())),
                |_| true,
            )
        }
        _ => select_fixtures(
            name,
            requester,
            search_scope
                .scopes(db)
                .map(|scope| fixture_name_candidates(db, scope)),
            |exposure| exposure_may_exist_at_runtime(db, exposure),
        ),
    }
}

/// Selects the fixtures exposed as `name` among the candidates of each scope searched, an earlier
/// scope's name shadowing a later one's, as [`fixtures_in_search_scope`] describes.
fn select_fixtures<'a, 'db: 'a>(
    name: &Name,
    requester: Definition<'db>,
    scopes: impl Iterator<Item = &'a [FixtureNameCandidate<'db>]>,
    may_exist_at_runtime: impl Fn(&FixtureExposure<'db>) -> bool,
) -> FxIndexMap<Definition<'db>, Vec<FixtureExposure<'db>>> {
    let mut seen_names = FxHashSet::default();
    let mut winning_name: Option<&Name> = None;
    let mut fixtures: FxIndexMap<Definition<'db>, Vec<FixtureExposure<'db>>> =
        FxIndexMap::default();

    for candidates in scopes {
        for name_candidate in candidates {
            let symbol_name = &name_candidate.name;
            // A name supplied by an earlier scope shadows the same name here.
            if !seen_names.insert(symbol_name) {
                continue;
            }

            for exposure in &name_candidate.exposures {
                // Request must match public name of the fixture
                if *name != exposure.name
                    // A fixture definition cannot fulfill a request for itself
                    || requester == exposure.fixture
                    || !may_exist_at_runtime(exposure)
                {
                    continue;
                }

                // Semantic-index traversal is unordered. Pytest registers fixture attributes in
                // sorted `dir()` order and selects the last registration, so retain bindings for
                // the lexicographically last matching attribute. Thus, if `first_fixture` and
                // `second_fixture` both expose `resource`, `second_fixture` wins.
                //
                // `dir()` ordering: https://docs.python.org/3/library/functions.html#dir
                // Fixture discovery: https://github.com/pytest-dev/pytest/blob/9.0.1/src/_pytest/fixtures.py#L1852-L1880
                // Registration order: https://github.com/pytest-dev/pytest/blob/9.0.1/src/_pytest/fixtures.py#L1788-L1797
                // Fixture selection: https://github.com/pytest-dev/pytest/blob/9.0.1/src/_pytest/fixtures.py#L583-L599
                match winning_name.map(|winner| winner.cmp(symbol_name)) {
                    Some(Ordering::Greater) => continue,
                    Some(Ordering::Less) | None => {
                        winning_name = Some(symbol_name);
                        fixtures.clear();
                    }
                    Some(Ordering::Equal) => {}
                }
                let exposures = fixtures.entry(exposure.fixture).or_default();
                if !exposures.contains(exposure) {
                    exposures.push(exposure.clone());
                }
            }
        }
    }

    fixtures
}

/// Returns applicable `conftest.py` files from nearest to outermost.
fn conftest_files<'db>(db: &'db dyn Db, request_file: ProgramFile<'db>) -> Vec<ProgramFile<'db>> {
    let Some(path) = request_file.file(db).path(db).as_system_path() else {
        return Vec::new();
    };

    let program = request_file.program(db);
    let Some(root) = program
        .search_paths(db)
        .first_party_roots()
        .filter(|root| path.starts_with(*root))
        .min_by_key(|root| root.components().count())
    else {
        return Vec::new();
    };
    let Some(request_directory) = path.parent() else {
        return Vec::new();
    };

    let start_directory = if path.file_name() == Some("conftest.py") {
        // The caller already searched the request file as a module search scope.
        // Start in its parent when it is itself a conftest to avoid searching
        // the same search scope twice.
        request_directory.parent()
    } else {
        Some(request_directory)
    };
    let Some(start_directory) = start_directory else {
        return Vec::new();
    };

    start_directory
        .ancestors()
        .take_while(|directory| directory.starts_with(root))
        .filter_map(|directory| system_path_to_file(db, directory.join("conftest.py")).ok())
        .map(|file| ProgramFile::new(db, file, program))
        .collect()
}

/// Returns a fixture declaration for a function with a canonical pytest fixture decorator, or for
/// an assignment that applies the decorator by calling it.
#[salsa::tracked(
    returns(ref),
    heap_size = ruff_memory_usage::heap_size,
)]
pub(super) fn fixture_declaration<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<FixtureDeclaration<'db>> {
    let function_ref = match definition.kind(db) {
        DefinitionKind::Function(function_ref) => function_ref,
        DefinitionKind::Assignment(assignment) => {
            let module = parsed_module(db, definition.python_file(db)).load(db);
            let application = fixture_application(db, definition, assignment.value(&module))?;
            return Some(FixtureDeclaration {
                definition,
                name: application.name,
                for_asyncio: application.for_asyncio,
            });
        }
        _ => return None,
    };
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let function = function_ref.node(&module);
    let first_decorator = &function.decorator_list.first()?.expression;
    let inference = function_known_decorators(db, definition);
    let expression = if is_static_method_of_class(db, definition, function) {
        // Pytest discovers fixtures on plugin classes through class attribute access. For
        // example:
        //
        // ```py
        // class LegacyTmpdirPlugin:
        //     @staticmethod
        //     @fixture
        //     def tmpdir(): ...
        // ```
        //
        // Accessing `LegacyTmpdirPlugin.tmpdir` invokes the `@staticmethod` descriptor and exposes
        // the fixture wrapper beneath it. Inspect the inner decorator to match that lookup.
        let fixture_decorator = function.decorator_list.get(1)?;
        &fixture_decorator.expression
    } else {
        first_decorator
    };
    let (callee, arguments) = match expression {
        ast::Expr::Call(call) => (call.func.as_ref(), Some(&call.arguments)),
        expression => (expression, None),
    };
    let Type::FunctionLiteral(decorator) = inference.expression_type(callee)? else {
        return None;
    };
    let known = decorator.known(db)?;
    if !known.declares_pytest_fixture() {
        return None;
    }

    let name = arguments.map_or(FixtureName::Default, |arguments| {
        fixture_name_from_arguments(db, arguments, &|expression| {
            inference.expression_type(expression)
        })
    });
    Some(FixtureDeclaration {
        definition,
        name,
        for_asyncio: known == KnownFunction::PytestAsyncioFixture,
    })
}

/// The fixture decorator applied by a call rather than as a decorator.
struct FixtureApplication<'ast> {
    /// The fixture's public name.
    name: FixtureName,
    /// The function the decorator wraps.
    function: &'ast ast::Expr,
    /// Whether the decorator is pytest-asyncio's.
    for_asyncio: bool,
}

/// Recognizes the fixture decorator called on a function in the value of an assignment, as
/// pytest-mock declares its fixtures:
///
/// ```py
/// mocker = pytest.fixture()(_mocker)
/// class_mocker = pytest.fixture(scope="class")(_mocker)
/// resource = pytest.fixture(make_resource)
/// ```
///
/// Pytest finds fixtures by the value of a module or class attribute, so each binding is a
/// fixture exactly as a decorated function is.
///
/// Only the import of the decorator is inferred. Inferring the assigned value would evaluate calls
/// in code that a fixture lookup has no reason to infer.
fn fixture_application<'db, 'ast>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    value: &'ast ast::Expr,
) -> Option<FixtureApplication<'ast>> {
    let call = value.as_call_expr()?;
    let [function] = &*call.arguments.args else {
        return None;
    };
    if function.is_starred_expr() {
        return None;
    }

    // `fixture(...)(function)`: the inner call configures the marker the outer one applies.
    if let ast::Expr::Call(marker) = call.func.as_ref()
        && call.arguments.keywords.is_empty()
        && marker.arguments.args.is_empty()
        && let Some(decorator) = imported_fixture_decorator(db, definition, &marker.func)
    {
        return Some(FixtureApplication {
            name: literal_fixture_name(&marker.arguments),
            function,
            for_asyncio: decorator == KnownFunction::PytestAsyncioFixture,
        });
    }

    // `fixture(function, ...)`
    let decorator = imported_fixture_decorator(db, definition, &call.func)?;
    Some(FixtureApplication {
        name: literal_fixture_name(&call.arguments),
        function,
        for_asyncio: decorator == KnownFunction::PytestAsyncioFixture,
    })
}

/// Returns the fixture decorator `expression` is, written as an imported name or as an attribute of
/// an imported module: pytest's, or pytest-asyncio's.
fn imported_fixture_decorator<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    expression: &ast::Expr,
) -> Option<KnownFunction> {
    let (root, attribute) = match expression {
        ast::Expr::Name(root) => (root, None),
        ast::Expr::Attribute(attribute) => match attribute.value.as_ref() {
            ast::Expr::Name(root) => (root, Some(&attribute.attr.id)),
            _ => return None,
        },
        _ => return None,
    };
    let Type::FunctionLiteral(function) = imported_value(db, definition, root, attribute)? else {
        return None;
    };
    function
        .known(db)
        .filter(|known| known.declares_pytest_fixture())
}

/// Returns the value an import binds to `root` in the module of `definition`, or the value of
/// `attribute` in the module that it binds.
fn imported_value<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    root: &ast::ExprName,
    attribute: Option<&Name>,
) -> Option<Type<'db>> {
    let import = end_of_scope_definition(db, definition.program_file(db), &root.id)?;
    if !matches!(
        import.kind(db),
        DefinitionKind::Import(_) | DefinitionKind::ImportFrom(_)
    ) {
        return None;
    }
    let imported = infer_definition_types(db, import).binding_type(import);
    let Some(attribute) = attribute else {
        return Some(imported);
    };
    let Type::ModuleLiteral(module) = imported else {
        return None;
    };
    // only pytest's and pytest-asyncio's own modules are asked for what they bind: nothing else can
    // be a fixture decorator or known not to make a fixture
    let module = module.module(db);
    if !matches!(
        module.name(db).first_component(),
        "pytest" | "_pytest" | "pytest_asyncio"
    ) {
        return Some(imported);
    }
    imported
        .member(db, &ProgramEnvironment::from_definition(import), attribute)
        .place
        .ignore_possibly_undefined()
}

/// Reads a fixture decorator's `name` argument from its literal.
fn literal_fixture_name(arguments: &ast::Arguments) -> FixtureName {
    let Some(keyword) = arguments.find_keyword("name") else {
        return FixtureName::Default;
    };
    match &keyword.value {
        ast::Expr::NoneLiteral(_) => FixtureName::Default,
        ast::Expr::StringLiteral(literal) if literal.value.is_empty() => FixtureName::Default,
        ast::Expr::StringLiteral(literal) => FixtureName::Explicit {
            name: Name::new(literal.value.to_str()),
            range: fixture_name_literal_range(&keyword.value, literal.value.to_str()),
        },
        ast::Expr::FString(f_string) => f_string_fixture_name(f_string),
        _ => FixtureName::Unknown,
    }
}

/// Returns the function a fixture declaration wraps, when nothing else stands between the fixture
/// and it: a function decorated by nothing but the fixture decorator, and in a class perhaps a
/// `staticmethod` above it, or the function an assignment applies the fixture decorator to.
///
/// A decorator below the fixture's changes what the fixture calls, so the function's own
/// annotations no longer say what the fixture provides.
#[salsa::tracked(returns(copy))]
pub(super) fn fixture_function<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<FunctionType<'db>> {
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let (function, decorators) = match definition.kind(db) {
        // a `staticmethod` above the fixture's decorator gives back what it holds
        DefinitionKind::Function(function) => {
            let static_method = is_static_method_of_class(db, definition, function.node(&module));
            (definition, if static_method { 2 } else { 1 })
        }
        DefinitionKind::Assignment(assignment) => {
            let application = fixture_application(db, definition, assignment.value(&module))?;
            let name = application.function.as_name_expr()?;
            let function = end_of_scope_definition(db, definition.program_file(db), &name.id)?;
            (function, 0)
        }
        _ => return None,
    };
    let DefinitionKind::Function(function_ref) = function.kind(db) else {
        return None;
    };
    if function_ref.node(&module).decorator_list.len() != decorators {
        return None;
    }
    infer_definition_types(db, function).function_type(function)
}

/// Returns whether the function `definition` defines is a method of a class whose outermost
/// decorator is `staticmethod`.
fn is_static_method_of_class<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    function: &ast::StmtFunctionDef,
) -> bool {
    definition.scope(db).node(db).scope_kind() == ScopeKind::Class
        && function.decorator_list.first().is_some_and(|decorator| {
            matches!(
                function_known_decorators(db, definition).expression_type(&decorator.expression),
                Some(Type::ClassLiteral(class)) if class.is_known(db, KnownClass::Staticmethod)
            )
        })
}

/// Returns whether `definition` is in an `if TYPE_CHECKING` block.
fn is_type_checking_only(db: &dyn Db, definition: Definition<'_>) -> bool {
    let file = definition.program_file(db);
    let module = parsed_module(db, file.python_file(db)).load(db);
    semantic_index(db, file).is_in_type_checking_block(
        definition.file_scope(db),
        definition.full_range(db, &module).range(),
    )
}

/// Returns whether an exposure's binding and fixture may exist at runtime.
///
/// Answering infers both, which under inferred signatures infers the body of the fixture, so this
/// is only asked of an exposure whose name is the requested one. A plugin is third-party code whose
/// other fixtures a request has no reason to infer.
fn exposure_may_exist_at_runtime<'db>(db: &'db dyn Db, exposure: &FixtureExposure<'db>) -> bool {
    may_exist_at_runtime(db, exposure.local_binding) && may_exist_at_runtime(db, exposure.fixture)
}

/// Returns fixture exposures contributed by a symbol definition, without inferring what it binds:
/// [`exposure_may_exist_at_runtime`] answers the part that needs it.
fn exposures_contributed_by_definition<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    symbol_name: &Name,
) -> Vec<FixtureExposure<'db>> {
    if definition.file(db).is_stub(db)
        && let Some(source_file) =
            stub_file_to_real_module(db, definition.program_file(db).resolver_file(db))
                .and_then(|module| module.file(db))
    {
        let source_file = ProgramFile::new(db, source_file, definition.program(db));
        let source_exposures = if definition.scope(db).node(db).scope_kind() == ScopeKind::Class {
            fixture_exposures_from_stub_class_definition(db, definition, source_file)
        } else {
            fixture_exposures_for_name_in_scope(
                db,
                global_scope(db, source_file),
                symbol_name.clone(),
            )
            .to_vec()
        };

        // The stub is the binding visible to callers. Keep the runtime fixture as the canonical
        // declaration, but don't link the stub's exposure to the runtime binding, so their
        // references remain in separate families. This matches reference behavior for ordinary
        // Python symbols.
        return source_exposures
            .into_iter()
            .map(|exposure| FixtureExposure {
                local_binding: definition,
                source_binding: None,
                ..exposure
            })
            .collect();
    }

    let kind = definition.kind(db);
    if !matches!(
        &kind,
        DefinitionKind::Function(_)
            | DefinitionKind::Assignment(_)
            | DefinitionKind::ImportFrom(_)
            | DefinitionKind::StarImport(_)
    ) {
        return Vec::new();
    }
    if is_type_checking_only(db, definition) {
        return Vec::new();
    }

    match kind {
        DefinitionKind::Function(_) | DefinitionKind::Assignment(_) => {
            let Some(declaration) = fixture_declaration(db, definition) else {
                return Vec::new();
            };
            let Some(exposure) = FixtureExposure::new(symbol_name, definition, declaration, None)
            else {
                return Vec::new();
            };
            vec![exposure]
        }
        DefinitionKind::ImportFrom(import) => {
            let parsed = parsed_module(db, definition.python_file(db)).load(db);
            fixture_exposures_from_import(
                db,
                definition,
                import.import(&parsed),
                import.alias(&parsed).name.id(),
                symbol_name,
            )
        }
        DefinitionKind::StarImport(import) => {
            let parsed = parsed_module(db, definition.python_file(db)).load(db);
            fixture_exposures_from_import(
                db,
                definition,
                import.import(&parsed),
                symbol_name,
                symbol_name,
            )
        }
        _ => Vec::new(),
    }
}

/// Returns fixture exposures for a stub class member from its runtime source class.
///
/// For example, given these corresponding files:
///
/// ```python
/// # plugin.pyi
/// class Plugin:
///     def resource(self): ...
///
/// # plugin.py
/// class Plugin:
///     @pytest.fixture
///     def resource(self): ...
/// ```
///
/// The stub definition yields the lexical path `["Plugin", "resource"]`. This function finds the
/// `Plugin` scope in the source file, then resolves the visible `resource` definitions in that scope.
fn fixture_exposures_from_stub_class_definition<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    source_file: ProgramFile<'db>,
) -> Vec<FixtureExposure<'db>> {
    let Some(path) = lexical_name_path_for_definition(db, definition) else {
        return Vec::new();
    };
    let mut path = path;
    let Some(member_name) = path.pop() else {
        return Vec::new();
    };

    let mut exposures = FxIndexSet::default();
    for source_scope in source_scopes_for_lexical_path(db, source_file, path.into_boxed_slice()) {
        exposures.extend(
            fixture_exposures_for_name_in_scope(db, *source_scope, member_name.clone())
                .iter()
                .cloned(),
        );
    }

    exposures.into_iter().collect()
}

/// Returns scopes in `source_file` with the given lexical path.
#[salsa::tracked(returns(deref), heap_size=ruff_memory_usage::heap_size)]
fn source_scopes_for_lexical_path<'db>(
    db: &'db dyn Db,
    source_file: ProgramFile<'db>,
    path: Box<[Name]>,
) -> Box<[ScopeId<'db>]> {
    let index = semantic_index(db, source_file);
    let parsed = parsed_module(db, source_file.python_file(db)).load(db);
    let mut scopes = vec![global_scope(db, source_file)];
    let mut next_scopes = FxIndexSet::default();

    for name in path {
        for scope in scopes {
            next_scopes.extend(
                index
                    .child_scopes(scope.file_scope_id(db))
                    .filter(|(_, child_scope)| {
                        matches!(child_scope.kind(), ScopeKind::Class | ScopeKind::Function)
                    })
                    .map(|(child_scope_id, _)| child_scope_id.to_scope_id(db, source_file))
                    .filter(|child_scope| child_scope.name(db, &parsed) == name.as_str()),
            );
        }
        if next_scopes.is_empty() {
            return Box::default();
        }
        scopes = next_scopes.drain(..).collect();
    }

    scopes.into_boxed_slice()
}

/// Returns fixture exposures supplied by a name's end-of-scope bindings.
#[allow(
    clippy::needless_pass_by_value,
    reason = "Salsa requires owned query keys, and lint expectations cannot observe diagnostics from the generated function"
)]
#[salsa::tracked(
    returns(deref),
    cycle_initial=|_, _, _, _, _| Box::default(),
    heap_size=ruff_memory_usage::heap_size
)]
fn fixture_exposures_for_name_in_scope<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    name: Name,
) -> Box<[FixtureExposure<'db>]> {
    let Some(symbol) = place_table(db, scope).symbol_id(name.as_str()) else {
        return Box::default();
    };

    let resolution = DefinitionResolution::from_bindings(
        db,
        use_def_map(db, scope).end_of_scope_symbol_bindings(symbol),
    );
    fixture_exposures_from_symbol_definitions(db, &name, resolution.definitions())
        .into_boxed_slice()
}

/// Follows an import to fixture exposures supplied by its target.
fn fixture_exposures_from_import<'db>(
    db: &'db dyn Db,
    importing_definition: Definition<'db>,
    import: &ast::StmtImportFrom,
    imported_name: &Name,
    local_name: &Name,
) -> Vec<FixtureExposure<'db>> {
    let program_file = importing_definition.program_file(db);
    let importing_file =
        ImportingFile::File(program_file.file(db), program_file.resolver_environment(db));
    let Some(imported_module) = resolve_module_for_import_from(db, importing_file, import) else {
        return Vec::new();
    };

    let Some(imported_file) = imported_module.file(db) else {
        return Vec::new();
    };
    let source_exposures = fixture_exposures_for_name_in_scope(
        db,
        global_scope(
            db,
            ProgramFile::new(db, imported_file, program_file.program(db)),
        ),
        imported_name.clone(),
    );

    source_exposures
        .iter()
        .filter_map(|source| {
            let declaration = fixture_declaration(db, source.fixture).as_ref()?;
            FixtureExposure::new(
                local_name,
                importing_definition,
                declaration,
                Some(source.local_binding),
            )
        })
        .collect()
}

/// Classifies the `name` argument to a fixture decorator.
fn fixture_name_from_arguments<'db>(
    db: &'db dyn Db,
    arguments: &ast::Arguments,
    expression_type: &impl Fn(&ast::Expr) -> Option<Type<'db>>,
) -> FixtureName {
    let Some(name_keyword) = arguments.find_keyword("name") else {
        return FixtureName::Default;
    };

    let from_syntax = || match &name_keyword.value {
        ast::Expr::FString(f_string) => f_string_fixture_name(f_string),
        _ => FixtureName::Unknown,
    };
    let Some(name_type) = expression_type(&name_keyword.value) else {
        return from_syntax();
    };
    if name_type.is_none(db) {
        return FixtureName::Default;
    }
    let Some(name) = name_type.as_string_literal().map(|string| string.value(db)) else {
        return from_syntax();
    };
    if name.is_empty() {
        return FixtureName::Default;
    }

    FixtureName::Explicit {
        name: Name::new(name),
        range: fixture_name_literal_range(&name_keyword.value, name),
    }
}

/// Returns the content range when `expression` spells `name` as one string literal.
fn fixture_name_literal_range(expression: &ast::Expr, name: &str) -> Option<TextRange> {
    expression
        .as_string_literal_expr()?
        .as_single_part_string()
        .filter(|literal| literal.as_str() == name)
        .map(ast::StringLiteral::content_range)
}

/// Returns a scope's lexical parent, skipping an intervening type-parameter scope.
fn non_type_parameter_parent(
    index: &ty_python_core::SemanticIndex<'_>,
    scope: FileScopeId,
) -> Option<FileScopeId> {
    let parent = index.parent_scope_id(scope)?;
    if index.scope(parent).kind() == ScopeKind::TypeParams {
        index.parent_scope_id(parent)
    } else {
        Some(parent)
    }
}

/// Returns whether a static mark supplies this parameter directly or cannot be interpreted.
fn mark_excludes_fixture<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    expression: &ast::Expr,
    parameter_name: &str,
    expression_type: impl Fn(&ast::Expr) -> Option<Type<'db>>,
) -> bool {
    let Some(call) = expression.as_call_expr() else {
        return false;
    };
    if !expression_type(&call.func)
        .is_some_and(|ty| ty.is_instance_of(db, KnownClass::PytestParametrizeMarkDecorator))
    {
        return false;
    }

    let Some(names) = call
        .arguments
        .find_argument_value("argnames", 0)
        .and_then(|argnames| {
            statically_known_parametrize_names(db, definition, argnames, &expression_type)
        })
    else {
        return true;
    };
    if !names.contains(&parameter_name) {
        return false;
    }

    is_indirect(
        db,
        definition,
        &call.arguments,
        parameter_name,
        &expression_type,
    ) != Some(true)
}

/// Returns whether a type is an instance of `class_name` from one of `modules`.
pub(super) fn is_known_class_instance(
    db: &dyn Db,
    definition: Definition<'_>,
    ty: Option<Type<'_>>,
    class_name: &str,
    modules: &[KnownModule],
) -> bool {
    let Some(Type::NominalInstance(instance)) = ty else {
        return false;
    };
    let environment = ProgramEnvironment::from_file(definition.program_file(db));
    let Some(class) = instance
        .class(db, &environment)
        .class_literal(db)
        .as_static()
    else {
        return false;
    };

    class.name(db) == class_name
        && file_to_module(db, class.program_file(db).resolver_file(db))
            .and_then(|module| module.known(db))
            .is_some_and(|module| modules.contains(&module))
}

/// Returns how `parameter_name` is configured by the `indirect` argument.
///
/// `Some(true)` means the parameter is definitely indirect, `Some(false)` means it is definitely
/// direct, and `None` preserves uncertainty when the argument cannot be interpreted statically.
fn is_indirect<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    arguments: &ast::Arguments,
    parameter_name: &str,
    expression_type: &impl Fn(&ast::Expr) -> Option<Type<'db>>,
) -> Option<bool> {
    let Some(expression) = arguments.find_argument_value("indirect", 2) else {
        return Some(false);
    };
    let ty = expression_type(expression)?;
    if ty == Type::bool_literal(true) {
        return Some(true);
    }
    if ty == Type::bool_literal(false) {
        return Some(false);
    }
    statically_known_parametrize_names(db, definition, expression, expression_type)
        .map(|names| names.contains(&parameter_name))
}

/// Returns statically known pytest parametrization names from a string or fixed-length iterable.
fn statically_known_parametrize_names<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    expression: &ast::Expr,
    expression_type: &impl Fn(&ast::Expr) -> Option<Type<'db>>,
) -> Option<Vec<&'db str>> {
    let ty = expression_type(expression)?;
    if let Some(string) = ty.as_string_literal() {
        return Some(
            string
                .value(db)
                .split(|character: char| character == ',' || character.is_whitespace())
                .filter(|name| !name.is_empty())
                .collect(),
        );
    }

    let environment = ProgramEnvironment::from_file(definition.program_file(db));
    extract_fixed_length_iterable_element_types(db, &environment, expression, |element| {
        expression_type(element).unwrap_or_else(Type::unknown)
    })?
    .iter()
    .map(|element| element.as_string_literal().map(|string| string.value(db)))
    .collect()
}

/// Returns the sole definition bound to a module symbol at the end of its scope.
pub(super) fn end_of_scope_definition<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: &str,
) -> Option<Definition<'db>> {
    let resolution = definitions_for_module_global(db, file, name)?;
    let [definition] = resolution.definitions() else {
        return None;
    };
    Some(*definition)
}

#[cfg(test)]
mod tests {
    use insta::assert_snapshot;
    use ruff_db::diagnostic::render::{FullRenderer, Renderer};
    use ruff_db::diagnostic::{
        Annotation, Diagnostic, DiagnosticId, DisplayDiagnosticConfig, Severity, SubDiagnostic,
        SubDiagnosticSeverity,
    };
    use ruff_db::files::system_path_to_file;
    use ruff_db::parsed::parsed_module;
    use ruff_db::system::{DbWithWritableSystem, SystemPathBuf};
    use ruff_python_ast as ast;
    use ruff_python_trivia::textwrap::dedent;
    use ruff_text_size::Ranged;
    use ty_python_core::definition::Definition;
    use ty_python_core::semantic_index;

    use super::super::plugins::{UnreadablePlugin, session_plugins};
    use super::Name;
    use super::{
        FixtureBinding, FixtureExposure, FixtureNameSource, PluginFixtures,
        end_of_scope_definition, fixture_bindings_for_parameter, fixture_exposures_for_definition,
        module_may_bind_fixture, plugin_fixtures, pytest_global_plugin_files,
    };
    use crate::Db as _;
    use crate::db::tests::{TestDb, TestDbBuilder};

    #[test]
    fn resolves_same_file_fixture_declarations_and_dependencies() {
        let test = PytestTestCase::new(
            "/src/test_example.py",
            r#"
import pytest
from pytest import fixture as make_fixture, yield_fixture

@pytest.fixture
def database(): ...

@make_fixture()
@pytest.mark.parametrize("database", [1])
def service(database): ...

@yield_fixture()
def legacy_cache(): ...

def test_use(database, service, legacy_cache): ...

def wrapper(function): return lambda: function()

@wrapper
@pytest.fixture
def wrapped(): ...

def test_wrapped(wrapped): ...

@staticmethod
@pytest.fixture
def module_staticmethod(): ...

def test_module_staticmethod(module_staticmethod): ...
"#,
        );

        let service = test.function("service");
        let test_use = test.function("test_use");
        let test_wrapped = test.function("test_wrapped");

        assert_snapshot!(service.fixture_resolution("database"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:10:13
           |
        10 | def service(database): ...
           |             ^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/test_example.py:6:5
          |
        6 | def database(): ...
          |     --------
        ");

        assert_snapshot!(test_use.fixture_resolution("database"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:15:14
           |
        15 | def test_use(database, service, legacy_cache): ...
           |              ^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/test_example.py:6:5
          |
        6 | def database(): ...
          |     --------
        ");

        assert_snapshot!(test_use.fixture_resolution("service"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:15:24
           |
        15 | def test_use(database, service, legacy_cache): ...
           |                        ^^^^^^^ fixture requested here
        info: Found 1 fixture
          --> src/test_example.py:10:5
           |
        10 | def service(database): ...
           |     -------
        ");

        assert_snapshot!(test_use.fixture_resolution("legacy_cache"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:15:33
           |
        15 | def test_use(database, service, legacy_cache): ...
           |                                 ^^^^^^^^^^^^ fixture requested here
        info: Found 1 fixture
          --> src/test_example.py:13:5
           |
        13 | def legacy_cache(): ...
           |     ------------
        ");

        assert_snapshot!(test_wrapped.fixture_resolution("wrapped"), @"No fixture resolved for parameter `wrapped`");
        assert_snapshot!(
            test.function("test_module_staticmethod")
                .fixture_resolution("module_staticmethod"),
            @"No fixture resolved for parameter `module_staticmethod`"
        );
    }

    #[test]
    fn honors_static_names_and_ignores_dynamic_names() {
        let test = PytestTestCase::new(
            "/src/test_example.py",
            r#"
import pytest

def fixture_name() -> str: ...

@pytest.fixture(name="public_name")
def implementation(): ...

@pytest.fixture(name="public_" + "name")
def later_implementation(): ...

@pytest.fixture(name=fixture_name())
def dynamic_implementation(): ...

def test_use(public_name, implementation, dynamic): ...
"#,
        );

        let test_use = test.function("test_use");

        assert_snapshot!(test_use.fixture_resolution("public_name"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:15:14
           |
        15 | def test_use(public_name, implementation, dynamic): ...
           |              ^^^^^^^^^^^ fixture requested here
        info: Found 1 fixture
          --> src/test_example.py:10:5
           |
        10 | def later_implementation(): ...
           |     --------------------
        ");

        assert_snapshot!(test_use.fixture_resolution("implementation"), @"No fixture resolved for parameter `implementation`");
        assert_snapshot!(test_use.fixture_resolution("dynamic"), @"No fixture resolved for parameter `dynamic`");
    }

    #[test]
    fn prefers_class_fixtures_and_skips_method_receivers() {
        let test = PytestTestCase::new(
            "/src/test_example.py",
            r#"
import pytest

@pytest.fixture
def value(): ...

class TestExample:
    @pytest.fixture
    def value(self): ...

    @pytest.fixture
    def dependent(self, value): ...

    def test_use(self, value, dependent): ...
"#,
        );

        let test_use = test.function("TestExample.test_use");
        let dependent = test.function("TestExample.dependent");

        assert_snapshot!(test_use.fixture_resolution("value"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:14:24
           |
        14 |     def test_use(self, value, dependent): ...
           |                        ^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/test_example.py:9:9
          |
        9 |     def value(self): ...
          |         -----
        ");

        assert_snapshot!(dependent.fixture_resolution("value"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:12:25
           |
        12 |     def dependent(self, value): ...
           |                         ^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/test_example.py:9:9
          |
        9 |     def value(self): ...
          |         -----
        ");

        assert_snapshot!(test_use.fixture_resolution("self"), @"No fixture resolved for parameter `self`");
    }

    #[test]
    fn uses_module_fixture_for_same_name_class_override() {
        let test = PytestTestCase::new(
            "/src/test_example.py",
            r#"
import pytest

@pytest.fixture
def value(): ...

class TestExample:
    @pytest.fixture
    def value(self, value): ...
"#,
        );

        let class_fixture = test.function("TestExample.value");

        assert_snapshot!(class_fixture.fixture_resolution("value"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:9:21
          |
        9 |     def value(self, value): ...
          |                     ^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/test_example.py:5:5
          |
        5 | def value(): ...
          |     -----
        ");
    }

    #[test]
    fn uses_lexical_context_for_fixture_dependencies() {
        let test = PytestTestCase::new(
            "/src/test_example.py",
            r#"
import pytest

@pytest.fixture
def dependency(): ...

@pytest.fixture
def consumer(dependency): ...

class TestExample:
    @pytest.fixture
    def dependency(self): ...

    def test_use(self, consumer): ...
"#,
        );

        let consumer = test.function("consumer");

        assert_snapshot!(consumer.fixture_resolution("dependency"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:8:14
          |
        8 | def consumer(dependency): ...
          |              ^^^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/test_example.py:5:5
          |
        5 | def dependency(): ...
          |     ----------
        ");
    }

    #[test]
    fn resolves_fixtures_in_test_class_bases() {
        let test = PytestTestCase::new(
            "/src/test_example.py",
            r#"
import pytest

class Base:
    @pytest.fixture
    def inherited(self): ...

class TestExample(Base):
    def test_use(self, inherited): ...

class TestShadowed(Base):
    inherited = None
    def test_use(self, inherited): ...

class TestAnnotated(Base):
    inherited: object
    def test_use(self, inherited): ...
"#,
        );

        let test_use = test.function("TestExample.test_use");
        let shadowed = test.function("TestShadowed.test_use");
        let annotated = test.function("TestAnnotated.test_use");

        assert_snapshot!(test_use.fixture_resolution("inherited"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:9:24
          |
        9 |     def test_use(self, inherited): ...
          |                        ^^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/test_example.py:6:9
          |
        6 |     def inherited(self): ...
          |         ---------
        ");

        assert_snapshot!(shadowed.fixture_resolution("inherited"), @"No fixture resolved for parameter `inherited`");

        assert_snapshot!(annotated.fixture_resolution("inherited"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:17:24
           |
        17 |     def test_use(self, inherited): ...
           |                        ^^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/test_example.py:6:9
          |
        6 |     def inherited(self): ...
          |         ---------
        ");
    }

    #[test]
    fn follows_test_class_mro() {
        let test = PytestTestCase::new(
            "/src/test_example.py",
            r#"
import pytest

class First:
    @pytest.fixture(name="resource")
    def first_fixture(self): ...

class Second:
    @pytest.fixture(name="resource")
    def second_fixture(self): ...

class TestExample(First, Second):
    def test_use(self, resource): ...
"#,
        );

        let test_use = test.function("TestExample.test_use");

        assert_snapshot!(test_use.fixture_resolution("resource"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:13:24
           |
        13 |     def test_use(self, resource): ...
           |                        ^^^^^^^^ fixture requested here
        info: Found 1 fixture
          --> src/test_example.py:10:9
           |
        10 |     def second_fixture(self): ...
           |         --------------
        ");
    }

    #[test]
    fn classifies_only_supported_fixture_requests() {
        let test = PytestTestCase::new(
            "/src/test_example.py",
            r#"
import pytest

@pytest.fixture
def value(): ...

def helper(value): ...

def test_defaults(positional_only, /, value=None, *args, **kwargs): ...

class Example:
    def test_method(value): ...
"#,
        );

        let helper = test.function("helper");
        let test_defaults = test.function("test_defaults");
        let example_method = test.function("Example.test_method");

        assert_snapshot!(helper.fixture_resolution("value"), @"No fixture resolved for parameter `value`");
        assert_snapshot!(test_defaults.fixture_resolution("positional_only"), @"No fixture resolved for parameter `positional_only`");
        assert_snapshot!(test_defaults.fixture_resolution("value"), @"No fixture resolved for parameter `value`");
        assert_snapshot!(test_defaults.fixture_resolution("args"), @"No fixture resolved for parameter `args`");
        assert_snapshot!(test_defaults.fixture_resolution("kwargs"), @"No fixture resolved for parameter `kwargs`");
        assert_snapshot!(example_method.fixture_resolution("value"), @"No fixture resolved for parameter `value`");
    }

    #[test]
    fn excludes_mock_patch_and_unittest_parameters() {
        let test = PytestTestCase::new(
            "/src/test_example.py",
            r#"
import unittest
from unittest import mock

import pytest

@pytest.fixture
def patched(): ...

@pytest.fixture
def value(): ...

@mock.patch("module.target")
def test_patched(patched, value): ...

class TestUnit(unittest.TestCase):
    def test_method(self, value): ...

@mock.patch.multiple("module", value=mock.DEFAULT)
def test_patch_multiple(value): ...

@mock.patch("module.target")
def test_legacy_patch(__patched, value): ...

@mock.patch.object(object, "attribute")
def test_patch_object(patched, value): ...

@mock.patch("module.target", new=mock.DEFAULT)
def test_explicit_default(patched, value): ...
"#,
        );

        let patched = test.function("test_patched");
        let unittest_method = test.function("TestUnit.test_method");
        let patch_multiple = test.function("test_patch_multiple");
        let legacy_patch = test.function("test_legacy_patch");
        let patch_object = test.function("test_patch_object");
        let explicit_default = test.function("test_explicit_default");

        assert_snapshot!(patched.fixture_resolution("patched"), @"No fixture resolved for parameter `patched`");
        assert_snapshot!(patch_object.fixture_resolution("patched"), @"No fixture resolved for parameter `patched`");
        assert_snapshot!(explicit_default.fixture_resolution("patched"), @"No fixture resolved for parameter `patched`");

        assert_snapshot!(patched.fixture_resolution("value"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:14:27
           |
        14 | def test_patched(patched, value): ...
           |                           ^^^^^ fixture requested here
        info: Found 1 fixture
          --> src/test_example.py:11:5
           |
        11 | def value(): ...
           |     -----
        ");

        assert_snapshot!(unittest_method.fixture_resolution("value"), @"No fixture resolved for parameter `value`");

        assert_snapshot!(patch_multiple.fixture_resolution("value"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:20:25
           |
        20 | def test_patch_multiple(value): ...
           |                         ^^^^^ fixture requested here
        info: Found 1 fixture
          --> src/test_example.py:11:5
           |
        11 | def value(): ...
           |     -----
        ");

        assert_snapshot!(legacy_patch.fixture_resolution("value"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:23:34
           |
        23 | def test_legacy_patch(__patched, value): ...
           |                                  ^^^^^ fixture requested here
        info: Found 1 fixture
          --> src/test_example.py:11:5
           |
        11 | def value(): ...
           |     -----
        ");
    }

    #[test]
    fn resolves_fixtures_for_nested_test_classes() {
        let test = PytestTestCase::new(
            "/src/test_example.py",
            r#"
import pytest

@pytest.fixture
def value(): ...

class TestOuter:
    @pytest.fixture
    def outer(self): ...

    class TestInner:
        def test_method(self, value, outer): ...
"#,
        );

        let nested_method = test.function("TestOuter.TestInner.test_method");

        assert_snapshot!(nested_method.fixture_resolution("value"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:12:31
           |
        12 |         def test_method(self, value, outer): ...
           |                               ^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/test_example.py:5:5
          |
        5 | def value(): ...
          |     -----
        ");

        assert_snapshot!(nested_method.fixture_resolution("outer"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:12:38
           |
        12 |         def test_method(self, value, outer): ...
           |                                      ^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/test_example.py:9:9
          |
        9 |     def outer(self): ...
          |         -----
        ");
    }

    #[test]
    fn resolves_fixture_after_positional_only_method_receiver() {
        let test = PytestTestCase::new(
            "/src/test_example.py",
            r#"
import pytest

@pytest.fixture
def value(): ...

class TestExample:
    def test_method(self, /, value): ...
"#,
        );

        let test_method = test.function("TestExample.test_method");

        assert_snapshot!(test_method.fixture_resolution("value"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:8:30
          |
        8 |     def test_method(self, /, value): ...
          |                              ^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/test_example.py:5:5
          |
        5 | def value(): ...
          |     -----
        ");
    }

    #[test]
    fn excludes_direct_parameters_and_keeps_indirect_parameters() {
        let test = PytestTestCase::new(
            "/src/test_example.py",
            r#"
import pytest
from pytest import mark as aliased_mark

@pytest.fixture
def value(): ...

@pytest.fixture
def other(): ...

@pytest.mark.parametrize("value", [1])
def test_direct(value): ...

@pytest.mark.parametrize("value", [1], True)
def test_indirect(value): ...

@pytest.mark.parametrize("value, other", [(1, 2)], indirect=["value"])
def test_mixed(value, other): ...

@aliased_mark.parametrize("value", [1])
def test_aliased_direct(value): ...

@aliased_mark.parametrize("value", [1], indirect=True)
def test_aliased_indirect(value): ...

parametrize = pytest.mark.parametrize

@parametrize("value", [1])
def test_bare_aliased_direct(value): ...

@pytest.mark.parametrize("value", [1])
class TestParametrized:
    def test_value(self, value): ...

@pytest.mark.parametrize("value", [1])
class TestOuter:
    class TestInner:
        def test_value(self, value): ...
"#,
        );

        let test_direct = test.function("test_direct");
        let test_indirect = test.function("test_indirect");
        let test_mixed = test.function("test_mixed");
        let test_aliased_direct = test.function("test_aliased_direct");
        let test_aliased_indirect = test.function("test_aliased_indirect");
        let test_bare_aliased_direct = test.function("test_bare_aliased_direct");
        let test_class_parametrized = test.function("TestParametrized.test_value");
        let test_outer_class_parametrized = test.function("TestOuter.TestInner.test_value");

        assert_snapshot!(test_direct.fixture_resolution("value"), @"No fixture resolved for parameter `value`");

        assert_snapshot!(test_indirect.fixture_resolution("value"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:15:19
           |
        15 | def test_indirect(value): ...
           |                   ^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/test_example.py:6:5
          |
        6 | def value(): ...
          |     -----
        ");

        assert_snapshot!(test_mixed.fixture_resolution("value"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:18:16
           |
        18 | def test_mixed(value, other): ...
           |                ^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/test_example.py:6:5
          |
        6 | def value(): ...
          |     -----
        ");

        assert_snapshot!(test_mixed.fixture_resolution("other"), @"No fixture resolved for parameter `other`");
        assert_snapshot!(test_aliased_direct.fixture_resolution("value"), @"No fixture resolved for parameter `value`");

        assert_snapshot!(test_bare_aliased_direct.fixture_resolution("value"), @"No fixture resolved for parameter `value`");

        assert_snapshot!(test_aliased_indirect.fixture_resolution("value"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:24:27
           |
        24 | def test_aliased_indirect(value): ...
           |                           ^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/test_example.py:6:5
          |
        6 | def value(): ...
          |     -----
        ");

        assert_snapshot!(test_class_parametrized.fixture_resolution("value"), @"No fixture resolved for parameter `value`");
        assert_snapshot!(test_outer_class_parametrized.fixture_resolution("value"), @"No fixture resolved for parameter `value`");
    }

    #[test]
    fn requires_a_default_pytest_test_module_name() {
        let test = PytestTestCase::new(
            "/src/example.py",
            r#"
import pytest

@pytest.fixture
def value(): ...

def test_use(value): ...
"#,
        );

        let test_use = test.function("test_use");

        assert_snapshot!(test_use.fixture_resolution("value"), @"No fixture resolved for parameter `value`");
    }

    #[test]
    fn resolves_imported_fixture_exposures() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/fixtures.py",
                    r#"
import pytest

@pytest.fixture
def resource(): ...

@pytest.fixture(name="public_name")
def implementation(): ...
"#,
                ),
                (
                    "/src/reexports.py",
                    r#"
from fixtures import resource as middle
"#,
                ),
                (
                    "/src/star_fixtures.py",
                    r#"
import pytest

@pytest.fixture
def star_fixture(): ...
"#,
                ),
                // Import the same explicitly named fixture twice to verify that its exposures are
                // deduplicated.
                (
                    "/src/test_example.py",
                    r#"
from fixtures import implementation, implementation as second_exposure
from reexports import middle as chained
from star_fixtures import *

def test_use(
    chained,
    public_name,
    resource,
    star_fixture,
): ...
"#,
                ),
            ],
        );

        let test_use = test.function("test_use");

        assert_snapshot!(test_use.fixture_resolution("chained"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:7:5
          |
        7 |     chained,
          |     ^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/fixtures.py:5:5
          |
        5 | def resource(): ...
          |     --------
        ");

        assert_snapshot!(test_use.fixture_resolution("public_name"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:8:5
          |
        8 |     public_name,
          |     ^^^^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/fixtures.py:8:5
          |
        8 | def implementation(): ...
          |     --------------
        ");

        assert_snapshot!(test_use.fixture_resolution("star_fixture"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:10:5
           |
        10 |     star_fixture,
           |     ^^^^^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/star_fixtures.py:5:5
          |
        5 | def star_fixture(): ...
          |     ------------
        ");

        assert_snapshot!(test_use.fixture_resolution("resource"), @"No fixture resolved for parameter `resource`");
    }

    #[test]
    fn resolves_fixture_alongside_cyclic_reexport() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/a.py",
                    r#"
import pytest

flag: bool
if flag:
    from b import resource
else:
    @pytest.fixture
    def resource(): ...
"#,
                ),
                (
                    "/src/b.py",
                    r#"
from a import resource
"#,
                ),
                (
                    "/src/test_example.py",
                    r#"
from a import resource

def test_use(resource): ...
"#,
                ),
            ],
        );

        let test_use = test.function("test_use");

        assert_snapshot!(test_use.fixture_resolution("resource"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:4:14
          |
        4 | def test_use(resource): ...
          |              ^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/a.py:9:9
          |
        9 |     def resource(): ...
          |         --------
        ");
    }

    #[test]
    fn resolves_imported_fixture_declarations_from_source_when_available() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                // Use the same symbol and fixture name at module and class scope so
                // stub mapping must preserve the class path.
                (
                    "/src/fixtures.py",
                    r#"
import pytest

@pytest.fixture(name="public_name")
def implementation(): ...

class Base:
    @pytest.fixture(name="public_name")
    def implementation(self): ...
"#,
                ),
                // Expose `implementation` only through a synthetic lazy binding in the stub.
                // The binding must survive long enough for fixture discovery to inspect the source.
                (
                    "/src/fixtures.pyi",
                    r#"
def initialize() -> None:
    global implementation
    implementation = ...

class Base:
    def implementation(self): ...
"#,
                ),
                (
                    "/src/test_example.py",
                    r#"
from fixtures import Base, implementation

def test_use(public_name): ...

class TestExample(Base):
    def test_inherited(self, public_name): ...
"#,
                ),
            ],
        );

        let test_use = test.function("test_use");

        assert_snapshot!(test_use.fixture_resolution("public_name"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:4:14
          |
        4 | def test_use(public_name): ...
          |              ^^^^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/fixtures.py:5:5
          |
        5 | def implementation(): ...
          |     --------------
        ");

        let test_inherited = test.function("TestExample.test_inherited");

        assert_snapshot!(test_inherited.fixture_resolution("public_name"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:7:30
          |
        7 |     def test_inherited(self, public_name): ...
          |                              ^^^^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/fixtures.py:9:9
          |
        9 |     def implementation(self): ...
          |         --------------
        ");

        let fixture = test.function_definition("/src/fixtures.py", "implementation");
        let stub = test.global_definition("/src/fixtures.pyi", "implementation");
        let stub_exposures = fixture_exposures_for_definition(&test.db, stub);
        assert_single_exposure(&stub_exposures, "public_name", stub, fixture, None);
    }

    #[test]
    fn resolves_fixture_declarations_from_stub_only_classes() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/plugin.pyi",
                    r#"
import pytest

class Plugin:
    @pytest.fixture
    def resource(self): ...
"#,
                ),
                (
                    "/src/test_example.py",
                    r#"
from plugin import Plugin

class TestExample(Plugin):
    def test_use(self, resource): ...
"#,
                ),
            ],
        );

        let test_use = test.function("TestExample.test_use");

        assert_snapshot!(test_use.fixture_resolution("resource"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:5:24
          |
        5 |     def test_use(self, resource): ...
          |                        ^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/plugin.pyi:6:9
          |
        6 |     def resource(self): ...
          |         --------
        ");
    }

    #[test]
    fn resolves_fixture_reexports_through_stub_only_modules() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/origin.pyi",
                    r#"
import pytest

@pytest.fixture
def module_fixture(): ...

@pytest.fixture
def class_fixture(): ...

@pytest.fixture
def star_fixture(): ...
"#,
                ),
                (
                    "/src/plugin.pyi",
                    r#"
from origin import module_fixture as module_fixture
from origin import *

class Plugin:
    from origin import class_fixture as class_fixture
"#,
                ),
                (
                    "/src/test_example.py",
                    r#"
from plugin import Plugin, module_fixture, star_fixture

def test_module(module_fixture, star_fixture): ...

class TestExample(Plugin):
    def test_use(self, class_fixture): ...
"#,
                ),
            ],
        );

        let test_module = test.function("test_module");
        let test_use = test.function("TestExample.test_use");

        assert_snapshot!(test_module.fixture_resolution("module_fixture"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:4:17
          |
        4 | def test_module(module_fixture, star_fixture): ...
          |                 ^^^^^^^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/origin.pyi:5:5
          |
        5 | def module_fixture(): ...
          |     --------------
        ");
        assert_snapshot!(test_module.fixture_resolution("star_fixture"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:4:33
          |
        4 | def test_module(module_fixture, star_fixture): ...
          |                                 ^^^^^^^^^^^^ fixture requested here
        info: Found 1 fixture
          --> src/origin.pyi:11:5
           |
        11 | def star_fixture(): ...
           |     ------------
        ");
        assert_snapshot!(test_use.fixture_resolution("class_fixture"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:7:24
          |
        7 |     def test_use(self, class_fixture): ...
          |                        ^^^^^^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/origin.pyi:8:5
          |
        8 | def class_fixture(): ...
          |     -------------
        ");
    }

    #[test]
    fn ignores_overwritten_imported_fixtures() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/origin.py",
                    r#"
import pytest

@pytest.fixture
def resource(): ...
"#,
                ),
                (
                    "/src/provider.py",
                    r#"
from origin import resource

resource = object()
"#,
                ),
                (
                    "/src/test_example.py",
                    r#"
from origin import resource as local_resource
from provider import resource

local_resource = object()

def test_use(local_resource, resource): ...
"#,
                ),
            ],
        );

        let test_use = test.function("test_use");

        assert_snapshot!(test_use.fixture_resolution("local_resource"), @"No fixture resolved for parameter `local_resource`");
        assert_snapshot!(test_use.fixture_resolution("resource"), @"No fixture resolved for parameter `resource`");
    }

    #[test]
    fn preserves_conditional_imported_fixture_definitions() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/first.py",
                    r#"
import pytest

@pytest.fixture
def first(): ...
"#,
                ),
                (
                    "/src/second.py",
                    r#"
import pytest

@pytest.fixture
def second(): ...
"#,
                ),
                (
                    "/src/test_example.py",
                    r#"
flag: bool

if flag:
    from first import first as resource
else:
    from second import second as resource

def test_use(resource): ...
"#,
                ),
            ],
        );

        let test_use = test.function("test_use");

        assert_snapshot!(test_use.fixture_resolution("resource"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:9:14
          |
        9 | def test_use(resource): ...
          |              ^^^^^^^^ fixture requested here
        info: Found 2 fixtures
         --> src/first.py:5:5
          |
        5 | def first(): ...
          |     -----
          |
         ::: src/second.py:5:5
          |
        5 | def second(): ...
          |     ------
        ");
    }

    #[test]
    fn ignores_local_fixture_declarations_unavailable_at_runtime() {
        let test = PytestTestCase::new(
            "/src/test_example.py",
            r#"
from typing import TYPE_CHECKING
import pytest

if TYPE_CHECKING:
    @pytest.fixture
    def typing_only(): ...

class Base:
    @pytest.fixture
    def resource(self): ...

class TestDerived(Base):
    if TYPE_CHECKING:
        @pytest.fixture
        def resource(self): ...

    def test_inherited(self, resource): ...

def test_use(typing_only): ...
"#,
        );

        let test_inherited = test.function("TestDerived.test_inherited");
        let test_use = test.function("test_use");

        assert_snapshot!(test_inherited.fixture_resolution("resource"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:18:30
           |
        18 |     def test_inherited(self, resource): ...
           |                              ^^^^^^^^ fixture requested here
        info: Found 1 fixture
          --> src/test_example.py:11:9
           |
        11 |     def resource(self): ...
           |         --------
        ");

        assert_snapshot!(test_use.fixture_resolution("typing_only"), @"No fixture resolved for parameter `typing_only`");
    }

    #[test]
    fn resolves_dependencies_for_fixture_declarations_unavailable_at_runtime() {
        let test = PytestTestCase::new(
            "/src/test_example.py",
            r#"
from typing import type_check_only
import pytest

@pytest.fixture
def dependency(): ...

@pytest.fixture
@type_check_only
def hidden(dependency): ...
"#,
        );

        let hidden = test.function("hidden");

        assert_snapshot!(hidden.fixture_resolution("dependency"), @"
        info[pytest-fixture]: Resolve fixture for parameter
          --> src/test_example.py:10:12
           |
        10 | def hidden(dependency): ...
           |            ^^^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/test_example.py:6:5
          |
        6 | def dependency(): ...
          |     ----------
        ");
    }

    #[test]
    fn ignores_imported_fixture_exposures_unavailable_at_runtime() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/fixtures.py",
                    r#"
import pytest

@pytest.fixture
def resource(): ...
"#,
                ),
                (
                    "/src/provider.py",
                    r#"
from typing import TYPE_CHECKING
import pytest

if TYPE_CHECKING:
    from fixtures import resource as typing_only_reexport

    @pytest.fixture
    def typing_only_declaration(): ...
"#,
                ),
                (
                    "/src/test_example.py",
                    r#"
from typing import TYPE_CHECKING

from provider import *

if False:
    from fixtures import resource as unreachable

if TYPE_CHECKING:
    from fixtures import resource as typing_only

def test_use(unreachable, typing_only, typing_only_declaration, typing_only_reexport): ...
"#,
                ),
            ],
        );

        let test_use = test.function("test_use");

        assert_snapshot!(test_use.fixture_resolution("unreachable"), @"No fixture resolved for parameter `unreachable`");
        assert_snapshot!(test_use.fixture_resolution("typing_only"), @"No fixture resolved for parameter `typing_only`");
        assert_snapshot!(test_use.fixture_resolution("typing_only_declaration"), @"No fixture resolved for parameter `typing_only_declaration`");
        assert_snapshot!(test_use.fixture_resolution("typing_only_reexport"), @"No fixture resolved for parameter `typing_only_reexport`");
    }

    #[test]
    fn resolves_conftest_fixtures_from_request_directory_to_first_party_root() {
        let test = PytestTestCase::with_files(
            "/src/tests/test_example.py",
            &[
                (
                    "/conftest.py",
                    r#"
import pytest

@pytest.fixture
def outside_root(): ...
"#,
                ),
                (
                    "/src/conftest.py",
                    r#"
import pytest

@pytest.fixture
def root_fixture(): ...

@pytest.fixture
def shadowed(): ...
"#,
                ),
                (
                    "/src/tests/conftest.py",
                    r#"
import pytest

@pytest.fixture
def shadowed(): ...
"#,
                ),
                (
                    "/src/sibling/conftest.py",
                    r#"
import pytest

@pytest.fixture
def sibling_fixture(): ...
"#,
                ),
                (
                    "/src/tests/test_example.py",
                    r#"
def test_use(
    root_fixture,
    shadowed,
    outside_root,
    sibling_fixture,
): ...
"#,
                ),
            ],
        );

        let test_use = test.function("test_use");

        assert_snapshot!(test_use.fixture_resolution("root_fixture"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/tests/test_example.py:3:5
          |
        3 |     root_fixture,
          |     ^^^^^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/conftest.py:5:5
          |
        5 | def root_fixture(): ...
          |     ------------
        ");

        assert_snapshot!(test_use.fixture_resolution("shadowed"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/tests/test_example.py:4:5
          |
        4 |     shadowed,
          |     ^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/tests/conftest.py:5:5
          |
        5 | def shadowed(): ...
          |     --------
        ");

        assert_snapshot!(test_use.fixture_resolution("outside_root"), @"No fixture resolved for parameter `outside_root`");

        assert_snapshot!(test_use.fixture_resolution("sibling_fixture"), @"No fixture resolved for parameter `sibling_fixture`");
    }

    #[test]
    fn resolves_conftest_providers_from_outermost_matching_first_party_root() {
        let test = PytestTestCase::with_files_and_src_roots(
            "/src/tests/test_example.py",
            &[
                (
                    "/conftest.py",
                    r#"
import pytest

@pytest.fixture
def outer_fixture(): ...
"#,
                ),
                (
                    "/src/tests/test_example.py",
                    r#"
def test_use(outer_fixture): ...
"#,
                ),
            ],
            // The relative environment roots `["src", "."]` resolve to these absolute paths.
            vec![SystemPathBuf::from("/src"), SystemPathBuf::from("/")],
        );

        assert_snapshot!(test.function("test_use").fixture_resolution("outer_fixture"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/tests/test_example.py:2:14
          |
        2 | def test_use(outer_fixture): ...
          |              ^^^^^^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> conftest.py:5:5
          |
        5 | def outer_fixture(): ...
          |     -------------
        ");
    }

    #[test]
    fn resolves_conftest_fixture_dependency_from_parent_conftest() {
        let test = PytestTestCase::with_files(
            "/src/project/conftest.py",
            &[
                (
                    "/src/conftest.py",
                    r#"
import pytest

@pytest.fixture
def resource(): ...
"#,
                ),
                (
                    "/src/project/conftest.py",
                    r#"
import pytest

@pytest.fixture
def consumer(resource): ...
"#,
                ),
            ],
        );

        let fixture = test.function("consumer");

        assert_snapshot!(fixture.fixture_resolution("resource"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/project/conftest.py:5:14
          |
        5 | def consumer(resource): ...
          |              ^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/conftest.py:5:5
          |
        5 | def resource(): ...
          |     --------
        ");
    }

    #[test]
    fn creating_conftest_updates_fixture_resolution() {
        let mut test = PytestTestCase::new(
            "/src/project/test_example.py",
            r#"
def test_use(resource): ...
"#,
        );

        assert_snapshot!(test.function("test_use").fixture_resolution("resource"), @"No fixture resolved for parameter `resource`");

        test.write_file(
            "/src/project/conftest.py",
            r#"
import pytest

@pytest.fixture
def resource(): ...
"#,
        );
        assert_snapshot!(test.function("test_use").fixture_resolution("resource"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/project/test_example.py:2:14
          |
        2 | def test_use(resource): ...
          |              ^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/project/conftest.py:5:5
          |
        5 | def resource(): ...
          |     --------
        ");
    }

    #[test]
    fn resolves_comma_separated_pytest_plugins_string() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/conftest.py",
                    r#"pytest_plugins = "invalid-name,missing,custom_fixtures""#,
                ),
                (
                    "/src/custom_fixtures.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def resource(): ...
                    "#,
                ),
                ("/src/test_example.py", "def test_use(resource): ..."),
            ],
        );

        test.function("test_use")
            .assert_fixture("resource", "/src/custom_fixtures.py", "resource");
    }

    #[test]
    fn resolves_pytest_plugins_imported_as_tuple() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                ("/src/conftest.py", "from registry import pytest_plugins"),
                (
                    "/src/registry.py",
                    r#"pytest_plugins = ("first", "second")"#,
                ),
                (
                    "/src/first.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def resource(): ...
                    "#,
                ),
                (
                    "/src/second.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def resource(): ...
                    "#,
                ),
                ("/src/test_example.py", "def test_use(resource): ..."),
            ],
        );

        test.function("test_use")
            .assert_fixture("resource", "/src/second.py", "resource");
    }

    #[test]
    fn resolves_conditional_pytest_plugins() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/conftest.py",
                    r#"
                    def enabled() -> bool: ...

                    if enabled():
                        pytest_plugins = ["custom_fixtures"]
                    else:
                        pytest_plugins = []
                    "#,
                ),
                (
                    "/src/custom_fixtures.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def resource(): ...
                    "#,
                ),
                ("/src/test_example.py", "def test_use(resource): ..."),
            ],
        );

        test.function("test_use")
            .assert_fixture("resource", "/src/custom_fixtures.py", "resource");
    }

    #[test]
    fn ignores_pytest_plugins_bound_only_when_type_checking() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/conftest.py",
                    r#"
                    from typing import TYPE_CHECKING

                    if TYPE_CHECKING:
                        pytest_plugins = ["custom_fixtures"]
                    "#,
                ),
                (
                    "/src/custom_fixtures.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def resource(): ...
                    "#,
                ),
                ("/src/test_example.py", "def test_use(resource): ..."),
            ],
        );

        let test_use = test.function("test_use");
        let parameter = test_use.parameter_definition("resource");
        assert!(fixture_bindings_for_parameter(&test.db, parameter).is_empty());
    }

    #[test]
    fn resolves_pytest_plugins_from_registering_module_directories() {
        let test = PytestTestCase::with_files(
            "/src/tests/unit/test_example.py",
            &[
                // `tests` is not a package, so pytest adds it to `sys.path` when importing its
                // conftest.
                (
                    "/src/tests/conftest.py",
                    r#"pytest_plugins = ["fixtures.resources"]"#,
                ),
                (
                    "/src/tests/fixtures/resources.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def resource(): ...
                    "#,
                ),
                (
                    "/src/tests/unit/test_example.py",
                    "def test_use(resource): ...",
                ),
            ],
        );

        test.function("test_use").assert_fixture(
            "resource",
            "/src/tests/fixtures/resources.py",
            "resource",
        );
    }

    /// basedpython: `--import-mode=importlib` imports a `conftest.py` without putting its
    /// directory on `sys.path`, so a plugin beside it is not found by its name
    #[test]
    fn importlib_import_mode_leaves_registering_module_directories_off_sys_path() {
        let test = PytestTestCase::with_files(
            "/src/tests/unit/test_example.py",
            &[
                (
                    "/src/pytest.ini",
                    "[pytest]\naddopts = --import-mode=importlib\n",
                ),
                (
                    "/src/tests/conftest.py",
                    r#"pytest_plugins = ["fixtures.resources"]"#,
                ),
                (
                    "/src/tests/fixtures/resources.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def resource(): ...
                    "#,
                ),
                (
                    "/src/tests/unit/test_example.py",
                    "def test_use(resource): ...",
                ),
            ],
        );

        let test_use = test.function("test_use");
        let parameter = test_use.parameter_definition("resource");
        assert!(fixture_bindings_for_parameter(&test.db, parameter).is_empty());
    }

    /// basedpython: a plugin only one binding of a conftest's `pytest_plugins` registers is
    /// registered by the test module's own `pytest_plugins` where the other binding is the one,
    /// so which of the session's plugins comes last is not known
    #[test]
    fn pytest_plugins_some_bindings_register_leave_later_registrations_undetermined() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/conftest.py",
                    r#"
                    def enabled() -> bool: ...

                    if enabled():
                        pytest_plugins = ["custom_fixtures"]
                    else:
                        pytest_plugins = []
                    "#,
                ),
                (
                    "/src/custom_fixtures.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def resource(): ...
                    "#,
                ),
                (
                    "/src/test_example.py",
                    r#"
                    pytest_plugins = ["custom_fixtures"]

                    def test_use(resource): ...
                    "#,
                ),
            ],
        );

        test.function("test_use")
            .assert_fixture("resource", "/src/custom_fixtures.py", "resource");
        let file = system_path_to_file(&test.db, "/src/test_example.py").expect("test file exists");
        let file = test.db.program_file(file);
        assert_eq!(
            session_plugins(&test.db, file)[0].unreadable(),
            Some(&UnreadablePlugin::ConditionalPlugin(
                "custom_fixtures".into()
            ))
        );
    }

    /// the session of `/src/test_example.py` in a project whose conftest is `conftest`
    fn conftest_session(conftest: &'static str) -> PytestTestCase {
        PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                ("/src/conftest.py", conftest),
                ("/src/test_example.py", "def test_use(widget, gadget): ..."),
            ],
        )
    }

    /// basedpython: a `pytest_generate_tests` hook supplies the names it parametrizes directly,
    /// and leaves every other fixture of the session determined
    #[test]
    fn generate_tests_hook_supplies_the_names_it_parametrizes() {
        let test = conftest_session(
            r#"
            def pytest_generate_tests(metafunc):
                if "widget" in metafunc.fixturenames:
                    metafunc.parametrize("widget, other", [(1, 2)])
            "#,
        );
        assert_eq!(test.session_reads(), (None, vec!["widget"]));
    }

    /// basedpython: a name parametrized indirectly is still a fixture request
    #[test]
    fn generate_tests_hook_parametrizing_indirectly_supplies_nothing() {
        let test = conftest_session(
            r#"
            def pytest_generate_tests(metafunc):
                metafunc.parametrize(["widget"], [1], indirect=True)
                metafunc.parametrize(argnames=("gadget",), argvalues=[1])
            "#,
        );
        assert_eq!(test.session_reads(), (None, vec!["gadget"]));
    }

    /// basedpython: anything that reaches `metafunc` other than its `parametrize` and its
    /// `fixturenames` may parametrize any name
    #[test]
    fn generate_tests_hook_passing_metafunc_on_supplies_any_name() {
        for conftest in [
            r#"
            def helper(metafunc): ...

            def pytest_generate_tests(metafunc):
                helper(metafunc)
            "#,
            r#"
            def pytest_generate_tests(metafunc):
                parametrize = metafunc.parametrize
                parametrize("widget", [1])
            "#,
            r#"
            def pytest_generate_tests(metafunc):
                metafunc.function.__name__
            "#,
            r#"
            def pytest_generate_tests(metafunc):
                metafunc.definition = None
            "#,
            r#"
            def pytest_generate_tests(metafunc):
                locals()["metafunc"].parametrize("gadget", [1])
            "#,
            r#"
            NAMES = "widget"

            def pytest_generate_tests(metafunc):
                metafunc.parametrize(NAMES, [1])
            "#,
            r#"
            def pytest_generate_tests(metafunc):
                metafunc.parametrize(*("gadget", [1]))
            "#,
            r#"
            def pytest_generate_tests(*args):
                args[0].parametrize("gadget", [1])
            "#,
            r#"
            def mark(function):
                return function

            @mark
            def pytest_generate_tests(metafunc): ...
            "#,
            r#"
            from elsewhere import pytest_generate_tests
            "#,
        ] {
            let test = conftest_session(conftest);
            assert_eq!(
                test.session_reads(),
                (
                    Some(UnreadablePlugin::GeneratesArguments("conftest".into())),
                    Vec::new()
                ),
                "{conftest}"
            );
        }
    }

    /// basedpython: the test item and configuration a hook reads off `metafunc` are taken to
    /// supply nothing, even passed on, as the ones every other hook receives are
    #[test]
    fn generate_tests_hook_reading_definition_and_config_supplies_only_what_it_parametrizes() {
        let test = conftest_session(
            r#"
            def collect(config, definition): ...

            def pytest_generate_tests(metafunc):
                collect(metafunc.config, metafunc.definition)
                if metafunc.definition.nodeid and metafunc.config.getini("names"):
                    metafunc.parametrize("widget", [1])
            "#,
        );
        assert_eq!(test.session_reads(), (None, vec!["widget"]));
    }

    /// how the plugins of `test`'s session resolve `name` for its `test_use`
    fn plugin_lookup(test: &PytestTestCase, name: &str) -> &'static str {
        let requester = test.function_definition(test.path, "test_use");
        match plugin_fixtures(
            &test.db,
            requester.program_file(&test.db),
            &Name::new(name),
            requester,
        ) {
            PluginFixtures::Found(_) => "found",
            PluginFixtures::Missing => "missing",
            PluginFixtures::Undetermined => "undetermined",
        }
    }

    /// a session whose conftest registers the plugin `factory`, whose source is `plugin`
    fn factory_plugin_session(plugin: &'static str) -> PytestTestCase {
        PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                ("/src/conftest.py", r#"pytest_plugins = ["factory"]"#),
                ("/src/factory.py", plugin),
                ("/src/test_example.py", "def test_use(): ..."),
            ],
        )
    }

    /// basedpython: a fixture declared in a function of a plugin may be bound to an attribute of
    /// it, under the name its decorator gives it
    #[test]
    fn plugin_fixtures_declared_in_functions_expose_the_names_they_are_given() {
        let test = factory_plugin_session(
            r#"
            import pytest

            def make_literal():
                @pytest.fixture(name="widget")
                def literal(): ...

                return literal

            class Factories:
                def make_patterned(self, scope):
                    @pytest.fixture(name=f"_{scope}_runner")
                    def patterned(): ...

                    return patterned

            def make_applied(impl):
                applied = pytest.fixture(name="applied_widget")(impl)
                return applied

            globals()["widget"] = make_literal()
            "#,
        );
        assert_eq!(plugin_lookup(&test, "widget"), "undetermined");
        assert_eq!(plugin_lookup(&test, "_function_runner"), "undetermined");
        assert_eq!(plugin_lookup(&test, "applied_widget"), "undetermined");
        assert_eq!(plugin_lookup(&test, "_function_runer"), "missing");
        assert_eq!(plugin_lookup(&test, "literal"), "missing");
        assert_eq!(plugin_lookup(&test, "patterned"), "missing");
        assert_eq!(plugin_lookup(&test, "gadget"), "missing");
    }

    /// basedpython: pytest names a fixture its decorator gives no name by the attribute holding
    /// it, so one declared in a function may have any name, and so may one with a computed name
    #[test]
    fn plugin_fixtures_declared_in_functions_without_a_literal_name_may_have_any_name() {
        for plugin in [
            r#"
            import pytest

            def make():
                @pytest.fixture
                def inner(): ...

                return inner
            "#,
            r#"
            import pytest

            def make(name):
                @pytest.fixture(name=name)
                def inner(): ...

                return inner
            "#,
        ] {
            let test = factory_plugin_session(plugin);
            assert_eq!(plugin_lookup(&test, "gadget"), "undetermined", "{plugin}");
        }
    }

    /// basedpython: a conftest or test module may bind a fixture declared in one of its functions
    /// to an attribute of itself, as a plugin may
    #[test]
    fn modules_may_bind_fixtures_declared_in_their_functions() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/conftest.py",
                    r#"
                    import pytest

                    def make(scope):
                        @pytest.fixture(name=f"_{scope}_runner")
                        def runner(): ...

                        return runner

                    globals()["_function_runner"] = make("function")
                    "#,
                ),
                (
                    "/src/test_example.py",
                    r#"
                    import pytest

                    def make():
                        @pytest.fixture
                        def inner(): ...

                        return inner

                    def test_use(): ...
                    "#,
                ),
            ],
        );
        let db = &test.db;
        let requester = test.function_definition(test.path, "test_use");
        let conftest =
            db.program_file(system_path_to_file(db, "/src/conftest.py").expect("conftest exists"));
        let module = requester.program_file(db);
        assert!(module_may_bind_fixture(
            db,
            conftest,
            "_function_runner",
            requester
        ));
        assert!(!module_may_bind_fixture(
            db,
            conftest,
            "_function_runer",
            requester
        ));
        assert!(!module_may_bind_fixture(db, conftest, "runner", requester));
        assert!(module_may_bind_fixture(db, module, "gadget", requester));
    }

    #[test]
    fn pytest_plugins_register_depth_first() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/conftest.py",
                    r#"pytest_plugins = ["first", "second"]"#,
                ),
                (
                    "/src/first.py",
                    r#"
                    import pytest

                    pytest_plugins = ["nested"]

                    @pytest.fixture
                    def resource(): ...
                    "#,
                ),
                // `first` is already registered, so pytest skips it here.
                (
                    "/src/nested.py",
                    r#"
                    import pytest

                    pytest_plugins = ["first"]

                    @pytest.fixture
                    def resource(): ...
                    "#,
                ),
                (
                    "/src/second.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def resource(): ...
                    "#,
                ),
                ("/src/test_example.py", "def test_use(resource): ..."),
            ],
        );

        // Pytest registers `nested` while registering `first`, so `second` is registered last and
        // its fixture takes precedence.
        test.function("test_use")
            .assert_fixture("resource", "/src/second.py", "resource");
    }

    #[test]
    fn pytest_plugins_register_each_name_once() {
        let test = PytestTestCase::with_files(
            "/src/tests/unit/test_example.py",
            &[
                ("/src/tests/conftest.py", r#"pytest_plugins = ["helper"]"#),
                (
                    "/src/tests/helper.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def resource(): ...
                    "#,
                ),
                (
                    "/src/tests/unit/helper.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def resource(): ...
                    "#,
                ),
                // The conftest already registered `helper`, so pytest skips this registration.
                (
                    "/src/tests/unit/test_example.py",
                    r#"
                    pytest_plugins = ["helper"]

                    def test_use(resource): ...
                    "#,
                ),
            ],
        );

        test.function("test_use")
            .assert_fixture("resource", "/src/tests/helper.py", "resource");
    }

    #[test]
    fn pytest_plugins_follow_conftest_and_test_module_registration_order() {
        let mut test = PytestTestCase::with_files(
            "/src/tests/test_example.py",
            &[
                ("/src/conftest.py", r#"pytest_plugins = ["first"]"#),
                ("/src/tests/conftest.py", r#"pytest_plugins = ["second"]"#),
                (
                    "/src/first.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def resource(): ...
                    "#,
                ),
                (
                    "/src/second.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def resource(): ...
                    "#,
                ),
                ("/src/test_plugin.py", r#"pytest_plugins = ["unrelated"]"#),
                (
                    "/src/unrelated.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def resource(): ...
                    "#,
                ),
                ("/src/tests/test_example.py", "def test_use(resource): ..."),
            ],
        );

        test.function("test_use")
            .assert_fixture("resource", "/src/second.py", "resource");

        test.write_file(
            "/src/tests/test_example.py",
            r#"
            pytest_plugins = ["unrelated"]

            def test_use(resource): ...
            "#,
        );
        test.function("test_use")
            .assert_fixture("resource", "/src/unrelated.py", "resource");
    }

    #[test]
    fn pytest_plugins_rank_below_local_fixtures_and_above_core_plugins() {
        let test = PytestTestCase::with_files(
            "/src/tests/test_example.py",
            &[
                (
                    "/src/conftest.py",
                    r#"pytest_plugins = ["custom_fixtures"]"#,
                ),
                (
                    "/src/custom_fixtures.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def conftest_override(): ...

                    @pytest.fixture
                    def module_override(): ...

                    @pytest.fixture
                    def core_value(): ...
                    "#,
                ),
                (
                    "/src/tests/conftest.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def conftest_override(): ...
                    "#,
                ),
                (
                    "/src/tests/test_example.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def module_override(): ...

                    def test_use(conftest_override, module_override, core_value): ...
                    "#,
                ),
            ],
        );

        let test_use = test.function("test_use");
        test_use.assert_fixture(
            "conftest_override",
            "/src/tests/conftest.py",
            "conftest_override",
        );
        test_use.assert_fixture(
            "module_override",
            "/src/tests/test_example.py",
            "module_override",
        );
        // The installed core plugins also define `core_value`.
        test_use.assert_fixture("core_value", "/src/custom_fixtures.py", "core_value");
    }

    #[test]
    fn legacy_tmpdir_plugin_takes_precedence_over_conftest_pytest_plugins() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/conftest.py",
                    r#"pytest_plugins = ["custom_fixtures"]"#,
                ),
                (
                    "/src/custom_fixtures.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def tmpdir(): ...
                    "#,
                ),
                ("/src/test_example.py", "def test_use(tmpdir): ..."),
            ],
        );

        test.function("test_use").assert_fixture(
            "tmpdir",
            "/.venv/lib/python3.13/site-packages/_pytest/legacypath.py",
            "LegacyTmpdirPlugin.tmpdir",
        );
    }

    #[test]
    fn resolves_builtin_pytest_plugin_names_before_project_modules() {
        let test = PytestTestCase::with_config(
            "/src/test_example.py",
            &[
                (
                    "/src/conftest.py",
                    r#"pytest_plugins = ["pytester", "custom_fixtures", "baseplugin"]"#,
                ),
                (
                    "/.venv/lib/python3.13/site-packages/_pytest/pytester.py",
                    r#"
                    import pytest

                    pytest_plugins = ["pytester_assertions"]

                    @pytest.fixture
                    def pytester(): ...
                    "#,
                ),
                (
                    "/.venv/lib/python3.13/site-packages/_pytest/pytester_assertions.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def assertions(): ...
                    "#,
                ),
                (
                    "/src/pytester.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def pytester(): ...
                    "#,
                ),
                (
                    "/src/baseplugin.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def core_value(): ...
                    "#,
                ),
                (
                    "/src/custom_fixtures.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def core_value(): ...
                    "#,
                ),
                (
                    "/src/test_example.py",
                    "def test_use(pytester, assertions, core_value): ...",
                ),
            ],
            r#"
            default_plugins = ("baseplugin",)
            builtin_plugins = {*default_plugins, "pytester", "pytester_assertions"}
            "#,
        );

        let test_use = test.function("test_use");
        test_use.assert_fixture(
            "pytester",
            "/.venv/lib/python3.13/site-packages/_pytest/pytester.py",
            "pytester",
        );
        test_use.assert_fixture(
            "assertions",
            "/.venv/lib/python3.13/site-packages/_pytest/pytester_assertions.py",
            "assertions",
        );
        // `baseplugin` names the default plugin that pytest already registered, so the project
        // module with the same name is not registered.
        test_use.assert_fixture("core_value", "/src/custom_fixtures.py", "core_value");
    }

    #[test]
    fn resolves_builtin_pytest_plugin_names_added_before_pytest_9() {
        let test = PytestTestCase::with_config(
            "/src/test_example.py",
            &[
                ("/src/conftest.py", r#"pytest_plugins = ["pytester"]"#),
                (
                    "/.venv/lib/python3.13/site-packages/_pytest/pytester.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def pytester(): ...
                    "#,
                ),
                (
                    "/src/pytester.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def pytester(): ...
                    "#,
                ),
                ("/src/test_example.py", "def test_use(pytester): ..."),
            ],
            r#"
            default_plugins = ("baseplugin",)
            builtin_plugins = set(default_plugins)
            builtin_plugins.add("pytester")
            "#,
        );

        test.function("test_use").assert_fixture(
            "pytester",
            "/.venv/lib/python3.13/site-packages/_pytest/pytester.py",
            "pytester",
        );
    }

    #[test]
    fn resolves_plugin_fixture_dependencies_through_registering_conftest() {
        let test = PytestTestCase::with_files(
            "/src/plugins/consumer.py",
            &[
                (
                    "/src/conftest.py",
                    r#"pytest_plugins = ["plugins.consumer", "plugins.provider"]"#,
                ),
                (
                    "/src/plugins/consumer.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def consumer(resource): ...
                    "#,
                ),
                (
                    "/src/plugins/provider.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def resource(): ...
                    "#,
                ),
            ],
        );

        test.function("consumer").assert_fixture(
            "resource",
            "/src/plugins/provider.py",
            "resource",
        );
    }

    #[test]
    fn creating_pytest_plugin_and_updating_registration_updates_resolution() {
        let mut test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/conftest.py",
                    r#"pytest_plugins: list[str] = ["custom_fixtures"]"#,
                ),
                ("/src/test_example.py", "def test_use(resource): ..."),
            ],
        );
        assert_snapshot!(test.function("test_use").fixture_resolution("resource"), @"No fixture resolved for parameter `resource`");

        test.write_file(
            "/src/custom_fixtures.py",
            r#"
            import pytest

            @pytest.fixture
            def resource(): ...
            "#,
        );
        test.function("test_use")
            .assert_fixture("resource", "/src/custom_fixtures.py", "resource");

        test.write_file("/src/conftest.py", "pytest_plugins = []");
        assert_snapshot!(test.function("test_use").fixture_resolution("resource"), @"No fixture resolved for parameter `resource`");
    }

    #[test]
    fn updating_nested_pytest_plugin_registration_updates_resolution() {
        let mut test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                ("/src/conftest.py", r#"pytest_plugins = ["first"]"#),
                (
                    "/src/first/__init__.py",
                    r#"pytest_plugins = ["first.second"]"#,
                ),
                (
                    "/src/first/second.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def resource(): ...
                    "#,
                ),
                ("/src/test_example.py", "def test_use(resource): ..."),
            ],
        );
        test.function("test_use")
            .assert_fixture("resource", "/src/first/second.py", "resource");

        test.write_file("/src/first/__init__.py", "pytest_plugins = []");
        assert_snapshot!(test.function("test_use").fixture_resolution("resource"), @"No fixture resolved for parameter `resource`");
    }

    #[test]
    fn resolves_installed_core_plugins_in_registration_order() {
        let test = PytestTestCase::new(
            "/src/test_example.py",
            r#"
def test_use(core_value, tmp_path, tmpdir, unused_fixture, request): ...
"#,
        );

        let test_use = test.function("test_use");

        assert_snapshot!(test_use.fixture_resolution("core_value"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:2:14
          |
        2 | def test_use(core_value, tmp_path, tmpdir, unused_fixture, request): ...
          |              ^^^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> .venv/lib/python3.13/site-packages/_pytest/override.py:5:5
          |
        5 | def core_value(): ...
          |     ----------
        ");

        assert_snapshot!(test_use.fixture_resolution("tmp_path"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:2:26
          |
        2 | def test_use(core_value, tmp_path, tmpdir, unused_fixture, request): ...
          |                          ^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> .venv/lib/python3.13/site-packages/_pytest/tmpdir.py:5:5
          |
        5 | def tmp_path(): ...
          |     --------
        ");

        assert_snapshot!(test_use.fixture_resolution("tmpdir"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:2:36
          |
        2 | def test_use(core_value, tmp_path, tmpdir, unused_fixture, request): ...
          |                                    ^^^^^^ fixture requested here
        info: Found 1 fixture
         --> .venv/lib/python3.13/site-packages/_pytest/legacypath.py:7:9
          |
        7 |     def tmpdir(): ...
          |         ------
        ");

        assert_snapshot!(test_use.fixture_resolution("unused_fixture"), @"No fixture resolved for parameter `unused_fixture`");
        assert_snapshot!(test_use.fixture_resolution("request"), @"No fixture resolved for parameter `request`");
        assert_eq!(
            test.global_plugin_files(),
            [
                "/.venv/lib/python3.13/site-packages/_pytest/baseplugin.py",
                "/.venv/lib/python3.13/site-packages/_pytest/legacypath.py",
                "/.venv/lib/python3.13/site-packages/_pytest/tmpdir.py",
                "/.venv/lib/python3.13/site-packages/_pytest/override.py",
            ]
        );
    }

    #[test]
    fn updating_core_plugin_registry_updates_fixture_resolution() {
        let mut test = PytestTestCase::with_config(
            "/src/test_example.py",
            &[(
                "/src/test_example.py",
                r#"
def test_use(core_value, tmp_path): ...
"#,
            )],
            r#"
essential_plugins = ("baseplugin",)
additional_plugins = ()
default_plugins = essential_plugins + additional_plugins
"#,
        );

        assert_snapshot!(test.function("test_use").fixture_resolution("core_value"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:2:14
          |
        2 | def test_use(core_value, tmp_path): ...
          |              ^^^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> .venv/lib/python3.13/site-packages/_pytest/baseplugin.py:5:5
          |
        5 | def core_value(): ...
          |     ----------
        ");

        test.write_file(
            "/.venv/lib/python3.13/site-packages/_pytest/config/__init__.py",
            r#"
default_plugins = ("tmpdir",)
"#,
        );

        assert_snapshot!(test.function("test_use").fixture_resolution("core_value"), @"No fixture resolved for parameter `core_value`");
        assert_snapshot!(test.function("test_use").fixture_resolution("tmp_path"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:2:26
          |
        2 | def test_use(core_value, tmp_path): ...
          |                          ^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> .venv/lib/python3.13/site-packages/_pytest/tmpdir.py:5:5
          |
        5 | def tmp_path(): ...
          |     --------
        ");
    }

    #[test]
    fn project_fixtures_shadow_installed_core_plugins() {
        let test = PytestTestCase::new(
            "/src/test_example.py",
            r#"
import pytest

@pytest.fixture
def core_value(): ...

def test_use(core_value): ...
"#,
        );

        let test_use = test.function("test_use");

        assert_snapshot!(test_use.fixture_resolution("core_value"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/test_example.py:7:14
          |
        7 | def test_use(core_value): ...
          |              ^^^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> src/test_example.py:5:5
          |
        5 | def core_value(): ...
          |     ----------
        ");
    }

    #[test]
    fn declines_dynamic_core_plugin_registries() {
        let test = PytestTestCase::with_config(
            "/src/test_example.py",
            &[(
                "/src/test_example.py",
                r#"
def test_use(core_value): ...
"#,
            )],
            r#"
def plugins() -> tuple[str, ...]:
    return ("baseplugin",)

default_plugins = plugins()
"#,
        );

        let test_use = test.function("test_use");

        assert_snapshot!(test_use.fixture_resolution("core_value"), @"No fixture resolved for parameter `core_value`");
    }

    #[test]
    fn skips_invalid_core_plugin_names() {
        let test = PytestTestCase::with_config(
            "/src/test_example.py",
            &[(
                "/src/test_example.py",
                r#"
"#,
            )],
            r#"
default_plugins = ("not-valid", "baseplugin")
"#,
        );

        assert_eq!(
            test.global_plugin_files(),
            ["/.venv/lib/python3.13/site-packages/_pytest/baseplugin.py"]
        );
    }

    #[test]
    fn preserves_fixture_exposure_provenance_across_imports() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/fixtures.py",
                    r#"
import pytest

@pytest.fixture
def resource(): ...
"#,
                ),
                (
                    "/src/reexports.py",
                    r#"
from fixtures import resource as helper
"#,
                ),
                (
                    "/src/test_example.py",
                    r#"
from reexports import helper

def test_use(helper): ...
"#,
                ),
            ],
        );

        let fixture = test.function_definition("/src/fixtures.py", "resource");
        let alias = test.global_definition("/src/reexports.py", "helper");
        let imported_alias = test.global_definition("/src/test_example.py", "helper");

        let fixture_exposures = fixture_exposures_for_definition(&test.db, fixture);
        let fixture_exposure =
            assert_single_exposure(&fixture_exposures, "resource", fixture, fixture, None);
        assert_eq!(
            fixture_exposure.name_source(&test.db),
            FixtureNameSource::Binding(fixture)
        );

        let alias_exposures = fixture_exposures_for_definition(&test.db, alias);
        assert_single_exposure(&alias_exposures, "helper", alias, fixture, Some(fixture));

        let imported_exposures = fixture_exposures_for_definition(&test.db, imported_alias);
        assert_single_exposure(
            &imported_exposures,
            "helper",
            imported_alias,
            fixture,
            Some(alias),
        );

        let test_use = test.function("test_use");
        let request = test_use.parameter_definition("helper");
        let bindings = fixture_bindings_for_parameter(&test.db, request);
        let [binding] = bindings else {
            panic!("fixture request should have one binding");
        };
        assert_eq!(binding.fixture(), fixture);
        assert_eq!(binding.exposures(), imported_exposures);
    }

    #[test]
    fn preserves_explicit_fixture_name_declarations() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/fixtures.py",
                    r#"
import pytest

@pytest.fixture(name="resource")
def implementation(): ...
"#,
                ),
                (
                    "/src/test_example.py",
                    r#"
from fixtures import implementation as helper

def test_use(resource): ...
"#,
                ),
            ],
        );

        let fixture = test.function_definition("/src/fixtures.py", "implementation");
        let alias = test.global_definition("/src/test_example.py", "helper");
        let alias_exposures = fixture_exposures_for_definition(&test.db, alias);
        let alias_exposure =
            assert_single_exposure(&alias_exposures, "resource", alias, fixture, Some(fixture));

        let FixtureNameSource::Explicit {
            fixture: declaring_fixture,
            declaration: Some(declaration),
        } = alias_exposure.name_source(&test.db)
        else {
            panic!("literal fixture name should retain its declaration range");
        };
        assert_eq!(declaring_fixture, fixture);
        let source = ruff_db::source::source_text(&test.db, declaration.file());
        assert_eq!(&source[declaration.range()], "resource");

        let test_use = test.function("test_use");
        let request = test_use.parameter_definition("resource");
        let bindings = fixture_bindings_for_parameter(&test.db, request);
        let [binding] = bindings else {
            panic!("explicit fixture request should have one binding");
        };
        assert_eq!(binding.exposures(), alias_exposures);
    }

    #[test]
    fn excludes_unavailable_definitions_from_fixture_exposures() {
        let test = PytestTestCase::new(
            "/src/test_example.py",
            r#"
import pytest

@pytest.fixture
def resource(): ...

resource = None
"#,
        );
        let fixture = test.function_definition("/src/test_example.py", "resource");

        assert!(fixture_exposures_for_definition(&test.db, fixture).is_empty());
    }

    /// basedpython: an f-string names the fixtures its pieces of literal text spell in order,
    /// whatever each replacement field produces
    #[test]
    fn f_string_fixture_name_is_a_pattern() {
        let name = |source: &str| {
            let parsed = ruff_python_parser::parse_expression(source).expect("valid expression");
            let ast::Expr::FString(f_string) = parsed.expr() else {
                panic!("`{source}` is not an f-string");
            };
            super::f_string_fixture_name(f_string)
        };
        let matches = |source: &str, candidate: &str| match name(source) {
            super::FixtureName::Pattern(pattern) => pattern.matches(candidate),
            name => panic!("`{source}` is {name:?}"),
        };

        assert!(matches(
            r#"f"_{scope}_scoped_runner""#,
            "_function_scoped_runner"
        ));
        assert!(matches(r#"f"_{scope}_scoped_runner""#, "__scoped_runner"));
        assert!(!matches(
            r#"f"_{scope}_scoped_runner""#,
            "_function_scoped_runer"
        ));
        assert!(!matches(r#"f"_{scope}_scoped_runner""#, "_scoped_runner"));
        assert!(matches(r#"f"a{b}c" f"{d}e""#, "acee"));
        assert!(!matches(r#"f"a{b}c" f"{d}e""#, "aec"));
        assert!(matches(r#"f"{x=}" "_runner""#, "x=1_runner"));
        assert!(!matches(r#"f"ab{x}ba""#, "aba"));

        assert_eq!(name(r#"f"{a}{b}""#), super::FixtureName::Unknown);
        assert_eq!(name(r#"f"""#), super::FixtureName::Default);
        assert_eq!(
            name(r#"f"resource" "s""#),
            super::FixtureName::Explicit {
                name: ast::name::Name::new("resources"),
                range: None
            }
        );
    }

    struct PytestTestCase {
        db: TestDb,
        path: &'static str,
    }

    impl PytestTestCase {
        fn new(path: &'static str, source: &'static str) -> Self {
            Self {
                db: pytest_db(path, source),
                path,
            }
        }

        fn with_files(path: &'static str, files: &[(&'static str, &'static str)]) -> Self {
            Self {
                db: pytest_db_with_files(files),
                path,
            }
        }

        fn with_files_and_src_roots(
            path: &'static str,
            files: &[(&'static str, &'static str)],
            src_roots: Vec<SystemPathBuf>,
        ) -> Self {
            Self {
                db: pytest_db_with_files_and_src_roots(files, src_roots),
                path,
            }
        }

        fn with_config(
            path: &'static str,
            files: &[(&'static str, &'static str)],
            config: &'static str,
        ) -> Self {
            Self {
                db: pytest_db_with_config(files, config),
                path,
            }
        }

        fn write_file(&mut self, path: &'static str, source: &'static str) {
            self.db
                .write_file(path, dedent(source))
                .expect("valid pytest test file update");
        }

        /// Returns the function `name` in the test case's main file.
        fn function<'test>(&'test self, name: &str) -> PytestTestFunction<'test> {
            PytestTestFunction {
                test: self,
                name: name.to_owned(),
            }
        }

        /// why the session of the main file cannot know every fixture, and which of `widget` and
        /// `gadget` its `pytest_generate_tests` hooks may supply
        fn session_reads(&self) -> (Option<UnreadablePlugin>, Vec<&'static str>) {
            let file = system_path_to_file(&self.db, self.path).expect("test file exists");
            let session = &session_plugins(&self.db, self.db.program_file(file))[0];
            let generated = ["widget", "gadget"]
                .into_iter()
                .filter(|name| session.generates(&Name::new(name)))
                .collect();
            (session.unreadable().cloned(), generated)
        }

        fn global_plugin_files(&self) -> Vec<String> {
            let file = system_path_to_file(&self.db, self.path).expect("test file exists");
            let file = self.db.program_file(file);
            pytest_global_plugin_files(&self.db, file.program(&self.db))
                .iter()
                .map(|file| {
                    file.file(&self.db)
                        .path(&self.db)
                        .to_string()
                        .replace('\\', "/")
                })
                .collect()
        }

        fn function_definition<'db>(&'db self, path: &str, name: &str) -> Definition<'db> {
            let file = system_path_to_file(&self.db, path).expect("test file exists");
            let file = self.db.program_file(file);
            let module = parsed_module(&self.db, file.python_file(&self.db)).load(&self.db);
            let function = find_function(module.suite(), name).expect("function exists");
            semantic_index(&self.db, file).expect_single_definition(function)
        }

        fn global_definition<'db>(&'db self, path: &str, name: &str) -> Definition<'db> {
            let file = system_path_to_file(&self.db, path).expect("test file exists");
            let file = self.db.program_file(file);
            end_of_scope_definition(&self.db, file, name).expect("global definition exists")
        }
    }

    struct PytestTestFunction<'test> {
        test: &'test PytestTestCase,
        name: String,
    }

    impl PytestTestFunction<'_> {
        #[track_caller]
        fn assert_fixture(&self, parameter_name: &str, path: &str, name: &str) {
            let parameter = self.parameter_definition(parameter_name);
            let fixtures = fixture_bindings_for_parameter(&self.test.db, parameter);
            assert_eq!(
                fixtures
                    .iter()
                    .map(FixtureBinding::fixture)
                    .collect::<Vec<_>>(),
                [self.test.function_definition(path, name)],
            );
        }

        fn fixture_resolution(&self, parameter_name: &str) -> String {
            let db = &self.test.db;
            let parameter = self.parameter_definition(parameter_name);
            let fixtures = fixture_bindings_for_parameter(db, parameter);
            if fixtures.is_empty() {
                return format!("No fixture resolved for parameter `{parameter_name}`");
            }

            let parameter_module = parsed_module(db, parameter.python_file(db)).load(db);
            let mut diagnostic = Diagnostic::new(
                DiagnosticId::lint("pytest-fixture"),
                Severity::Info,
                "Resolve fixture for parameter",
            );
            diagnostic.annotate(
                Annotation::primary(parameter.focus_range(db, &parameter_module).into())
                    .message("fixture requested here"),
            );

            let mut resolved = SubDiagnostic::new(
                SubDiagnosticSeverity::Info,
                format_args!(
                    "Found {} fixture{}",
                    fixtures.len(),
                    if fixtures.len() == 1 { "" } else { "s" }
                ),
            );
            for binding in fixtures {
                let fixture = binding.fixture();
                let module = parsed_module(db, fixture.python_file(db)).load(db);
                resolved.annotate(Annotation::secondary(
                    fixture.focus_range(db, &module).into(),
                ));
            }
            diagnostic.sub(resolved);

            FullRenderer::new(db, &DisplayDiagnosticConfig::new("ty").context(0))
                .display(&[diagnostic])
                .to_string()
                .replace('\\', "/")
        }

        fn parameter_definition<'db>(&'db self, parameter_name: &str) -> Definition<'db> {
            let db = &self.test.db;
            let file = system_path_to_file(db, self.test.path).expect("test file exists");
            let file = db.program_file(file);
            let module = parsed_module(db, file.python_file(db)).load(db);
            let function = find_function(module.suite(), &self.name).expect("test function exists");
            let index = semantic_index(db, file);
            let parameter = function
                .parameters
                .iter()
                .find(|candidate| candidate.name().as_str() == parameter_name)
                .expect("test parameter exists");
            match parameter {
                ast::AnyParameterRef::Variadic(parameter) => {
                    index.expect_single_definition(parameter)
                }
                ast::AnyParameterRef::NonVariadic(parameter) => {
                    index.expect_single_definition(parameter)
                }
            }
        }
    }

    fn assert_single_exposure<'a, 'db>(
        exposures: &'a [FixtureExposure<'db>],
        name: &str,
        local_binding: Definition<'db>,
        fixture: Definition<'db>,
        source_binding: Option<Definition<'db>>,
    ) -> &'a FixtureExposure<'db> {
        let [exposure] = exposures else {
            panic!("expected exactly one fixture exposure, got {exposures:#?}");
        };
        assert_eq!(exposure.name(), name);
        assert_eq!(exposure.local_binding(), local_binding);
        assert_eq!(exposure.fixture(), fixture);
        assert_eq!(exposure.source_binding(), source_binding);
        exposure
    }

    fn find_function<'ast>(
        statements: &'ast [ast::Stmt],
        selector: &str,
    ) -> Option<&'ast ast::StmtFunctionDef> {
        if let Some((class_name, nested)) = selector.split_once('.') {
            return statements.iter().find_map(|statement| {
                let class = statement.as_class_def_stmt()?;
                (class.name.as_str() == class_name)
                    .then(|| find_function(&class.body, nested))
                    .flatten()
            });
        }

        statements.iter().find_map(|statement| {
            statement
                .as_function_def_stmt()
                .filter(|function| function.name.as_str() == selector)
        })
    }

    fn pytest_db(path: &'static str, source: &'static str) -> TestDb {
        pytest_db_with_files(&[(path, source)])
    }

    fn pytest_db_with_files(files: &[(&'static str, &'static str)]) -> TestDb {
        pytest_db_with_files_and_src_roots(files, vec![SystemPathBuf::from("/src")])
    }

    fn pytest_db_with_files_and_src_roots(
        files: &[(&'static str, &'static str)],
        src_roots: Vec<SystemPathBuf>,
    ) -> TestDb {
        // basedpython: every pytest declares `builtin_plugins`, which says whether a plugin name
        // is imported from `_pytest`, and a plugin name is not resolved without it
        pytest_db_with_config_and_src_roots(
            files,
            src_roots,
            r#"
essential_plugins = ("baseplugin",)
default_plugins = (
    *essential_plugins,
    "legacypath",
    "tmpdir",
    "_pytest.tmpdir",
    "override",
    "_pytest.override",
)
builtin_plugins = {*default_plugins}
"#,
        )
    }

    fn pytest_db_with_config(
        files: &[(&'static str, &'static str)],
        config: &'static str,
    ) -> TestDb {
        pytest_db_with_config_and_src_roots(files, vec![SystemPathBuf::from("/src")], config)
    }

    fn pytest_db_with_config_and_src_roots(
        files: &[(&'static str, &'static str)],
        src_roots: Vec<SystemPathBuf>,
        config: &'static str,
    ) -> TestDb {
        let config = dedent(config);
        let sources: Vec<_> = files
            .iter()
            .map(|(path, source)| (*path, dedent(source)))
            .collect();
        let mut builder = TestDbBuilder::new()
            .with_src_roots(src_roots)
            .with_third_party_packages()
            .with_file(
                "/.venv/lib/python3.13/site-packages/_pytest/__init__.py",
                r#"
"#,
            )
            .with_file(
                "/.venv/lib/python3.13/site-packages/_pytest/__init__.pyi",
                r#"
"#,
            )
            .with_file(
                "/.venv/lib/python3.13/site-packages/_pytest/config/__init__.py",
                &config,
            )
            .with_file(
                "/.venv/lib/python3.13/site-packages/_pytest/mark/__init__.pyi",
                "",
            )
            .with_file(
                "/.venv/lib/python3.13/site-packages/_pytest/mark/structures.pyi",
                r#"
class MarkDecorator:
    def __call__(self, *args: object, **kwargs: object) -> object: ...

class _ParametrizeMarkDecorator(MarkDecorator): ...

class MarkGenerator:
    parametrize: _ParametrizeMarkDecorator
"#,
            )
            .with_file(
                "/.venv/lib/python3.13/site-packages/_pytest/fixtures.pyi",
                r#"
from typing import Any, Callable

def fixture(
    function: Callable[..., Any] | None = ...,
    *,
    name: str | None = ...,
) -> Any: ...

def yield_fixture(
    function: Callable[..., Any] | None = ...,
    *,
    name: str | None = ...,
) -> Any: ...
"#,
            )
            .with_file(
                "/.venv/lib/python3.13/site-packages/pytest/__init__.pyi",
                r#"
from _pytest.fixtures import fixture as fixture, yield_fixture as yield_fixture
from _pytest.mark.structures import MarkGenerator

mark: MarkGenerator
"#,
            )
            .with_file(
                "/.venv/lib/python3.13/site-packages/_pytest/baseplugin.py",
                r#"
from _pytest.fixtures import fixture

@fixture
def core_value(): ...
"#,
            )
            .with_file(
                "/.venv/lib/python3.13/site-packages/_pytest/legacypath.py",
                r#"
from _pytest.fixtures import fixture

class LegacyTmpdirPlugin:
    @staticmethod
    @fixture
    def tmpdir(): ...
"#,
            )
            .with_file(
                "/.venv/lib/python3.13/site-packages/_pytest/tmpdir.py",
                r#"
from _pytest.fixtures import fixture

@fixture
def tmp_path(): ...
"#,
            )
            .with_file(
                "/.venv/lib/python3.13/site-packages/_pytest/override.py",
                r#"
from _pytest.fixtures import fixture

@fixture
def core_value(): ...
"#,
            )
            .with_file(
                "/.venv/lib/python3.13/site-packages/_pytest/unused.py",
                r#"
from _pytest.fixtures import fixture

@fixture
def unused_fixture(): ...
"#,
            );
        for (path, source) in &sources {
            builder = builder.with_file(*path, source);
        }
        builder.build().expect("valid pytest test database")
    }
}
