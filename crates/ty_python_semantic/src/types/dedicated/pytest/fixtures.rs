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
//! - A [`FixtureDeclaration`] is a function decorated with `pytest.fixture`, `pytest.yield_fixture`,
//!   or `pytest_asyncio.fixture`.
//! - A [`FixtureExposure`] is the name under which that declaration is available during fixture
//!   lookup. The decorator's `name` argument can make this differ from the Python binding name.
//! - A fixture request is a parameter that pytest fills from a fixture, in a collected test or in
//!   another fixture function (see [`super::requested_fixture_names`]).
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

use std::cell::RefCell;

use itertools::Either;
use ruff_db::files::FileRange;
use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_python_ast::helpers::{TypeModifier, is_dunder};
use ruff_python_ast::visitor::{self, Visitor, walk_expr};
use ruff_python_ast::{self as ast, PythonVersion, name::Name};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::{FxHashMap, FxHashSet};
use ty_module_resolver::{
    ImportingFile, KnownModule, Module, ModuleName, SearchPath, distribution_index, file_to_module,
    resolve_module, resolve_module_for_import_from, resolve_real_module,
    resolve_real_module_confident, stub_file_to_real_module,
};
use ty_python_core::ast_ids::try_scoped_use_id;
use ty_python_core::definition::{
    Definition, DefinitionKind, DefinitionState, ParameterDefinitionNodeKind,
};
use ty_python_core::place::{PlaceExprRef, PlaceTable};
use ty_python_core::scope::{FileScopeId, NodeWithScopeKind, ScopeId, ScopeKind};
use ty_python_core::symbol::{ScopedSymbolId, Symbol};
use ty_python_core::{
    BindingWithConstraintsIterator, EnclosingSnapshotResult, Program, ProgramFile, Truthiness,
    UseDefMap, global_scope, place_table, semantic_index, use_def_map,
};

use super::is_available_at_home;
use super::nodes::{module_hook_scopes, with_registered};
use super::plugins::{PluginScope, installed_plugins, session_plugins};
use crate::lexical_name_path::lexical_name_path_for_definition;
use crate::place::definitions::{DefinitionResolution, definitions_for_module_global};
use crate::place::known_module_symbol;
use crate::reachability::{
    evaluate_assuming_calls_return, is_range_reachable, literal_condition_truthiness,
};
use crate::types::call::CallArguments;
use crate::types::function::{FunctionType, KnownFunction};
use crate::types::generics::Specialization;
use crate::types::infer::{function_known_decorators, infer_definition_types, original_class_type};
use crate::types::{
    ClassBase, ClassLiteral, KnownClass, ProgramEnvironment, RestrictedType, Type, binding_type,
    definition_expression_type, may_exist_at_runtime,
};
use crate::{Db, FxIndexMap, FxIndexSet};

mod names;

/// the definitions that may supply a name of `scope` once it has run, from `bindings`, the name's
/// bindings at the end of the scope, with every call before them taken to return (see
/// [`DefinitionResolution::from_bindings_assuming_calls_return`])
///
/// whether a fixture is bound once its module or class body has run never asks whether a call
/// before it ends the scope: that would infer the body of the function it calls, which may be a
/// test or a fixture whose parameters are looked up among these very fixtures. a call that ends a
/// module fails its import, and pytest then runs none of the module's fixtures
fn end_of_scope_resolution<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    bindings: BindingWithConstraintsIterator<'db, 'db>,
) -> DefinitionResolution<'db> {
    DefinitionResolution::from_bindings_assuming_calls_return(
        db,
        &ProgramEnvironment::from_scope(scope),
        bindings,
    )
}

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
/// whether the parameter is a request at all, and what it resolves to, is decided by the same
/// model the checker types and reports requests by (see `lookup_fixture`), so navigation
/// lands on a fixture exactly where the checker takes the parameter's type from one
///
/// pytest resolves a request at B from the test that uses `consumer`, not from where `consumer` is
/// declared. consider this example:
///
/// ```py
/// import pytest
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
/// requested at C, `consumer` is given `TestOverride.dependency`, and no other test uses it, so
/// that is what B resolves to. were it also requested by a test of the module itself, B would
/// resolve to both fixtures
pub fn fixture_bindings_for_parameter<'db>(
    db: &'db dyn Db,
    parameter: Definition<'db>,
) -> &'db [FixtureBinding<'db>] {
    super::project::assert_outside_home("pytest::fixtures::fixture_bindings_for_parameter");
    fixture_bindings_for_parameter_query(db, parameter)
}

/// see [`fixture_bindings_for_parameter`]
#[salsa::tracked(
    returns(deref),
    heap_size = ruff_memory_usage::heap_size,
)]
fn fixture_bindings_for_parameter_query<'db>(
    db: &'db dyn Db,
    parameter: Definition<'db>,
) -> Box<[FixtureBinding<'db>]> {
    let DefinitionKind::Parameter(ParameterDefinitionNodeKind::Parameter(_, _)) =
        parameter.kind(db)
    else {
        return Box::default();
    };
    let Some(name) = parameter
        .place(db)
        .as_symbol()
        .map(|symbol| place_table(db, parameter.scope(db)).symbol(symbol).name())
    else {
        return Box::default();
    };
    let index = semantic_index(db, parameter.program_file(db));
    let Some(function_ref) = index.scope(parameter.file_scope(db)).node().as_function() else {
        return Box::default();
    };
    let function_definition = index.expect_single_definition(db, function_ref);
    let Some(function) =
        infer_definition_types(db, function_definition).function_type(function_definition)
    else {
        return Box::default();
    };
    if !super::is_fixture_request(db, function, name) {
        return Box::default();
    }

    match super::lookup_fixture(db, function, name) {
        super::FixtureLookup::Found(fixtures) => fixtures
            .iter()
            .map(|(fixture, found)| FixtureBinding {
                request: parameter,
                fixture: *fixture,
                exposures: found.exposures.clone().into_boxed_slice(),
            })
            .collect(),
        // pytest makes `request` itself rather than taking it from a fixture's declaration
        super::FixtureLookup::Request
        | super::FixtureLookup::Undetermined(_)
        | super::FixtureLookup::Missing => Box::default(),
    }
}

/// the fixtures a request resolves to, which are equally viable, each with the exposures through
/// which it is found
pub(super) type FoundFixtures<'db> = FxIndexMap<Definition<'db>, Vec<FixtureExposure<'db>>>;

/// The fixtures that the plugins of `request_file`'s session provide under `name`.
pub(super) enum PluginFixtures<'db> {
    /// the fixtures of the latest-registered plugins that provide one
    Found(FoundFixtures<'db>),
    /// No plugin provides one, in any session that may run the file.
    Missing,
    /// The session that names the file itself provides none, but one the checker cannot read
    /// (its [`super::plugins::UnreadablePlugin`] says why) or one under a configuration further
    /// out may. Or which of the plugins that provide one pytest uses is not known: two entry
    /// points provide one, or the entry point that does may not load. Or the plugin held, which
    /// binds the name to something that may be a fixture it does not declare
    Undetermined(Option<PluginScope<'db>>),
}

/// Resolves `name` among the plugins registered for `request_file`'s session.
///
/// `requester` is the function asking for the fixture: a fixture never fulfils its own request.
pub(super) fn plugin_fixtures<'db>(
    db: &'db dyn Db,
    request_file: ProgramFile<'db>,
    name: &Name,
    requester: Option<Definition<'db>>,
) -> PluginFixtures<'db> {
    plugin_fixtures_from(db, request_file, name, requester, None)
}

/// what the plugin fixture `fixture`, of `request_file`'s session, finds when it asks for `name`,
/// the name pytest found it under: the fixtures of the plugins registered before its own that
/// provide one, which pytest finds behind it (`_get_active_fixturedef` steps one fixture further
/// out). the order of the plugins the session registers one after another is known, as a module's
/// `pytest_plugins` names them:
///
/// ```py
/// pytest_plugins = ["fixtures.first", "fixtures.second"]  # `second`'s `db` asks for `first`'s
/// ```
///
/// where another plugin registered together with `fixture`'s in an order nothing records provides
/// one, which of them is behind it is not known
pub(super) fn plugin_fixtures_behind<'db>(
    db: &'db dyn Db,
    request_file: ProgramFile<'db>,
    name: &Name,
    fixture: Definition<'db>,
) -> PluginFixtures<'db> {
    plugin_fixtures_from(db, request_file, name, Some(fixture), Some(fixture))
}

/// see [`plugin_fixtures`]. with `behind`, the groups of the first session are searched only from
/// the one after the group that provides `behind` (see [`plugin_fixtures_behind`])
fn plugin_fixtures_from<'db>(
    db: &'db dyn Db,
    request_file: ProgramFile<'db>,
    name: &Name,
    requester: Option<Definition<'db>>,
    behind: Option<Definition<'db>>,
) -> PluginFixtures<'db> {
    for (index, session) in session_plugins(db, request_file).iter().enumerate() {
        // whether the groups searched are behind the one providing `behind`
        let mut passed = behind.is_none() || index != 0;
        for group in session.plugin_groups() {
            let plugins = group.plugins();
            if !passed {
                if let Some(behind) = behind {
                    let provided = fixtures_in_plugin_group(db, name, None, plugins);
                    if provided.contains_key(&behind) {
                        // another fixture of the name the group provides may be registered either
                        // side of it
                        if provided.len() > 1 {
                            return PluginFixtures::Undetermined(None);
                        }
                        passed = true;
                    }
                }
                continue;
            }
            // a binding of the name in a plugin registered later shadows the ones before it
            if let Some(plugin) = plugins
                .iter()
                .find(|plugin| binds_unread_fixture(db, name, plugin.search_scope(db)))
            {
                return PluginFixtures::Undetermined(Some(*plugin));
            }
            let fixtures = fixtures_in_plugin_group(db, name, requester, plugins);
            if fixtures.is_empty() {
                continue;
            }
            // a session under a configuration further out provides it
            if index != 0
                // pytest registers the entry points in the order it finds the distributions,
                // which nothing records, so which of two fixtures of the name comes last is not
                // known
                || group.is_unordered() && fixtures.len() > 1
                // the plugins that provide it may not load, as another entry point of their name
                // loads in their place
                || plugins.iter().all(|plugin| {
                    session.may_not_load(*plugin)
                        || fixtures_in_plugin_group(db, name, requester, &[*plugin]).is_empty()
                })
            {
                return PluginFixtures::Undetermined(None);
            }
            return PluginFixtures::Found(fixtures);
        }
        // a fixture the session does not provide is behind something the checker does not read
        if !passed {
            return PluginFixtures::Undetermined(None);
        }
        if session.unreadable().is_some()
            || session.generates(name)
            || session
                .groups()
                .flatten()
                .any(|plugin| may_provide_any_fixture(db, plugin.search_scope(db)))
        {
            return PluginFixtures::Undetermined(None);
        }
    }
    if plugins_registered_at_runtime_may_provide(db, request_file, name, requester) {
        return PluginFixtures::Undetermined(None);
    }
    PluginFixtures::Missing
}

/// whether a plugin that a `conftest.py` applying to `request_file`, or a plugin of its session,
/// registers while pytest runs may provide a fixture of `name`, as one a `pytest_configure` gives
/// `config.pluginmanager.register` does (see [`with_registered`]). pytest reads the fixtures of a
/// plugin as it is registered, at any time, so where it is registered among the rest is not known
fn plugins_registered_at_runtime_may_provide<'db>(
    db: &'db dyn Db,
    request_file: ProgramFile<'db>,
    name: &Name,
    requester: Option<Definition<'db>>,
) -> bool {
    let Some(scopes) = with_registered(db, module_hook_scopes(db, request_file)) else {
        return true;
    };
    scopes.into_iter().any(|scope| {
        let PluginScope::Class(_) = scope else {
            return false;
        };
        let search_scope = scope.search_scope(db);
        binds_unread_fixture(db, name, search_scope)
            || may_provide_any_fixture(db, search_scope)
            || !fixtures_in_plugin_group(db, name, requester, &[scope]).is_empty()
    })
}

/// the fixtures a module, or the classes a method is defined in, provide under a name
pub(super) enum ScopeFixtures<'db> {
    /// the fixtures found: for classes, those of the innermost class whose hierarchy provides one
    Found(FoundFixtures<'db>),
    /// none does, and none binds the name to anything that may be a fixture
    Missing,
    /// one may provide a fixture the model does not read
    Undetermined,
}

/// the classes `definition` is defined in, innermost first: those whose bodies hold it directly or
/// through other class bodies
pub(super) fn enclosing_classes<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> impl Iterator<Item = Definition<'db>> {
    let index = semantic_index(db, definition.program_file(db));
    std::iter::successors(Some(definition.file_scope(db)), move |scope| {
        non_type_parameter_parent(index, *scope)
    })
    .map_while(move |scope| index.scope(scope).node().as_class())
    .map(move |class| index.expect_single_definition(db, class))
}

/// resolves `name` among the fixtures one class a test is collected under provides, through its
/// hierarchy, as pytest finds them on the class it collects the test from. `requester` is the
/// function asking for the fixture, which never fulfils its own request
pub(super) fn class_fixtures<'db>(
    db: &'db dyn Db,
    class: Definition<'db>,
    name: &Name,
    overrider: Option<Overrider<'db>>,
) -> ScopeFixtures<'db> {
    let Some(class) = original_class_type(db, class) else {
        return ScopeFixtures::Undetermined;
    };
    let search_scope = FixtureSearchScope::Class(class);
    // a binding that may hold a fixture of this very name shadows the ones found, and one that may
    // hold a fixture of any name only stands for one that is not found. a class body that writes
    // its namespace without naming what it binds may rebind the attribute a fixture found is in
    if binds_unread_fixture(db, name, search_scope)
        || class.iter_mro(db).any(|base| {
            base.into_class()
                .and_then(|base| base.static_class_literal_and_specialization(db))
                .is_some_and(|(base, _)| class_rebinds_unseen_names(db, base.body_scope(db)))
        })
    {
        return ScopeFixtures::Undetermined;
    }
    let fixtures = fixtures_in_search_scope(db, name, overrider, search_scope);
    if !fixtures.is_empty() {
        ScopeFixtures::Found(fixtures)
    } else if may_provide_any_fixture(db, search_scope) {
        ScopeFixtures::Undetermined
    } else {
        ScopeFixtures::Missing
    }
}

/// the specialization that `class`, a class a test is collected under, gives the class whose body
/// declares `fixture`, a fixture [`class_fixtures`] finds through it: that class's entry in the
/// method resolution order of `class`, which solves the type variables of what the fixture
/// provides, as `Base.value -> T` provides `int` for the tests of `TestInt(Base[int])`
///
/// `None` where no entry of the order declares the fixture, as for a module's fixture that a class
/// body binds, where that entry is not generic, or where `class` declares the fixture itself, which
/// leaves the fixture's type variables unsolved. a base the order holds unspecialized, as
/// `class TestRaw(Base)` does, has its type variables' defaults. the order holds each class once:
/// of bases that specialize one class two ways, which is reported as an invalid generic class, the
/// leftmost is read
pub(super) fn inherited_specialization<'db>(
    db: &'db dyn Db,
    class: Definition<'db>,
    fixture: Definition<'db>,
) -> Option<Specialization<'db>> {
    let class = original_class_type(db, class)?;
    let declaring_scope = fixture.scope(db);
    let declares = |ancestor: ClassBase<'db>| {
        ancestor
            .into_class()
            .and_then(|ancestor| ancestor.static_class_literal_and_specialization(db))
            .filter(|(ancestor, _)| ancestor.body_scope(db) == declaring_scope)
    };
    let mut mro = class.iter_mro(db);
    // the order gives `class` itself its type variables' defaults, but a fixture it declares sees
    // the class's own type variables, which each subclass collecting its tests may solve otherwise:
    //
    // ```py
    // class Base[T = int]:
    //     @pytest.fixture
    //     def value(self) -> T: ...
    //
    //     def test_value(self, value): ...  # `str` under `TestStr(Base[str])`
    // ```
    if mro.next().and_then(declares).is_some() {
        return None;
    }
    mro.find_map(declares)
        .and_then(|(_, specialization)| specialization)
}

/// returns whether an attribute of `search_scope` holds `fixture` under `name`, so that a request of
/// `fixture` for `name` asks for the one it overrides: the fixture a lookup of `name` finds there, or
/// one behind it (see [`select_fixtures`])
pub(super) fn registers<'db>(
    db: &'db dyn Db,
    search_scope: FixtureSearchScope<'db>,
    name: &Name,
    fixture: Definition<'db>,
) -> bool {
    exposures_in_search_scope(db, name, search_scope)
        .iter()
        .any(|(_, exposure)| exposure.fixture == fixture)
}

/// whether `search_scope` holds `fixture` in an attribute, whatever name it is registered under
pub(super) fn holds<'db>(
    db: &'db dyn Db,
    search_scope: FixtureSearchScope<'db>,
    fixture: Definition<'db>,
) -> bool {
    exposed_fixtures(db, search_scope).any(|(_, held)| held == fixture)
}

/// resolves `name` among the fixtures a module, a test module or a `conftest.py`, provides: those
/// it declares and those it imports, each under the name pytest finds it by
///
/// pytest takes every attribute of the module that holds a fixture, however it came to hold it, and
/// names the fixture by that attribute unless its decorator names it:
///
/// ```py
/// from helpers import resource  # a fixture named `resource`
/// from helpers import resource as other  # a fixture named `other`
/// from helpers import *  # every public fixture of `helpers`, by its name there
/// ```
///
/// `overrider` is the fixture asking for the one it overrides, which never fulfils its own request
pub(super) fn module_fixtures<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: &Name,
    overrider: Option<Overrider<'db>>,
) -> ScopeFixtures<'db> {
    // as among the plugins, a binding that may hold a fixture of this very name shadows the ones
    // found, and one that may hold a fixture of any name only stands for one that is not found
    let search_scope = FixtureSearchScope::Scope(global_scope(db, file));
    // a write through its namespace that may rebind any attribute may rebind one that holds a
    // fixture found
    if binds_unread_fixture(db, name, search_scope) || unbound_fixtures(db, file).may_rebind(name) {
        return ScopeFixtures::Undetermined;
    }
    let fixtures = fixtures_in_search_scope(db, name, overrider, search_scope);
    if !fixtures.is_empty() {
        ScopeFixtures::Found(fixtures)
    } else if may_provide_any_fixture(db, search_scope) {
        ScopeFixtures::Undetermined
    } else {
        ScopeFixtures::Missing
    }
}

/// Returns whether a plugin binds `name` to something that may be a fixture but is not recognized as
/// a declaration of one.
fn binds_unread_fixture<'db>(
    db: &'db dyn Db,
    name: &Name,
    search_scope: FixtureSearchScope<'db>,
) -> bool {
    search_scope
        .scopes(db)
        .any(|scope| scope_binds_unread_fixture(db, scope, name.clone()))
}

/// returns whether [`unread_fixtures`] finds that `scope` may expose a fixture it does not
/// recognise as `name`, asking only the bindings that may: those of `name` itself, those whose
/// fixture an f-string names, which may be a pattern `name` matches (see
/// [`f_string_named_patterns`]), and those the checker does not reach that are `name`'s or whose
/// decorator spells it
///
/// as for [`unread_fixtures`], no fixture is the fixpoint's start
#[allow(
    clippy::needless_pass_by_value,
    reason = "Salsa requires owned query keys, and lint expectations cannot observe diagnostics from the generated function"
)]
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _, _| false,
    heap_size = ruff_memory_usage::heap_size,
)]
fn scope_binds_unread_fixture<'db>(db: &'db dyn Db, scope: ScopeId<'db>, name: Name) -> bool {
    let _home =
        super::project::HomeComputation::enter("pytest::fixtures::scope_binds_unread_fixture");
    if let Some(symbol) = place_table(db, scope).symbol_id(&name) {
        let resolution = end_of_scope_resolution(
            db,
            scope,
            use_def_map(db, scope).end_of_scope_symbol_bindings(symbol),
        );
        for definition in resolution.definitions().iter().copied() {
            match unread_definition(db, definition, &name) {
                UnreadDefinition::Pattern { pattern, .. } if pattern.matches(&name) => {
                    return true;
                }
                UnreadDefinition::Unread(UnreadBinding::OwnName | UnreadBinding::AnyName) => {
                    return true;
                }
                _ => {}
            }
        }
    }

    if f_string_named_patterns(db, scope)
        .iter()
        .any(|pattern| pattern.matches(&name))
    {
        return true;
    }

    // a binding the checker does not reach exposes its own name, or one a string literal in its
    // decorator spells, as `runtime_only_declaration` reads no other
    let scope_names = names::scope_names(db, scope);
    if runtime_only_definitions(db, scope)
        .iter()
        .filter(|(symbol, _)| *symbol == name || scope_names.may_give_literally(symbol, &name))
        .any(|(symbol, definition)| {
            matches!(
                runtime_only_binding(db, symbol, *definition),
                (exposed, UnreadBinding::OwnName) if exposed == name
            )
        })
    {
        return true;
    }

    scope.node(db).scope_kind().is_module() && {
        let declared = &unbound_fixtures(db, scope.program_file(db)).unread;
        declared.names.contains(&name)
            || declared
                .patterns
                .iter()
                .any(|pattern| pattern.matches(&name))
    }
}

/// the patterns [`unread_fixtures`] finds the fixtures of `scope` whose decorator names them by an
/// f-string may be named by, read once for every name a lookup asks for
///
/// as for [`unread_fixtures`], reading a declaration may meet a lookup in a cycle, which starts
/// from none
#[salsa::tracked(
    returns(deref),
    cycle_initial = |_, _, _, _| Box::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn f_string_named_patterns<'db>(db: &'db dyn Db, scope: ScopeId<'db>) -> Box<[NamePattern]> {
    let _home = super::project::HomeComputation::enter("pytest::fixtures::f_string_named_patterns");
    let table = place_table(db, scope);
    let use_def = use_def_map(db, scope);
    let mut patterns = Vec::new();
    for symbol in names::scope_names(db, scope).f_string_named() {
        let Some(symbol_id) = table.symbol_id(symbol) else {
            continue;
        };
        let resolution =
            end_of_scope_resolution(db, scope, use_def.end_of_scope_symbol_bindings(symbol_id));
        for definition in resolution.definitions().iter().copied() {
            if let UnreadDefinition::Pattern { pattern, .. } =
                unread_definition(db, definition, symbol)
            {
                patterns.push(pattern.clone());
            }
        }
    }
    patterns.into_boxed_slice()
}

/// Returns whether a plugin may provide a fixture of any name, so that one no plugin is found to
/// provide may still exist.
pub(super) fn may_provide_any_fixture<'db>(
    db: &'db dyn Db,
    search_scope: FixtureSearchScope<'db>,
) -> bool {
    if let FixtureSearchScope::Class(class) = search_scope
        && class_may_gain_attributes(db, class)
    {
        return true;
    }
    search_scope
        .scopes(db)
        .any(|scope| unread_fixtures(db, scope).any_name)
}

/// what leaves the fixtures of `name` that `search_scope` provides unread, as the check pass
/// names it: see [`unread_fixture_source`]
pub(super) struct UnreadFixtureSource<'db> {
    /// the first binding that may hold a fixture of the name the checker does not read
    pub(super) binding: Option<Definition<'db>>,
    /// every such binding holds a value of a dynamic type, or of a union with a dynamic element,
    /// and nothing else of the scope is unread: a readable source of a dynamic value, as
    /// `of = pytest.importorskip("of")` is where `of` doesn't resolve
    pub(super) dynamic: bool,
}

/// the bindings of `search_scope` that leave its fixtures of `name` unread (see
/// [`module_fixtures`] and [`class_fixtures`]), read once the file is checked, for the report that
/// names them: those of `name` and those that may hold a fixture of any name. a namespace write,
/// a binding the checker does not reach, a declaration whose name is not read or a class that may
/// gain attributes is a source of no binding, which is never dynamic
pub(super) fn unread_fixture_source<'db>(
    db: &'db dyn Db,
    search_scope: FixtureSearchScope<'db>,
    name: &Name,
) -> UnreadFixtureSource<'db> {
    let mut bindings: Vec<Definition<'db>> = Vec::new();
    let mut structural = matches!(search_scope, FixtureSearchScope::Class(class) if class_may_gain_attributes(db, class));
    for scope in search_scope.scopes(db) {
        let table = place_table(db, scope);
        for (symbol_id, symbol_bindings) in
            use_def_map(db, scope).all_end_of_scope_symbol_bindings()
        {
            let symbol = table.symbol(symbol_id).name();
            let resolution = end_of_scope_resolution(db, scope, symbol_bindings);
            for definition in resolution.definitions().iter().copied() {
                match unread_definition(db, definition, symbol) {
                    UnreadDefinition::Read
                    | UnreadDefinition::Unread(UnreadBinding::NotAFixture) => {}
                    UnreadDefinition::Unnamed { .. } => {
                        structural = true;
                        bindings.push(definition);
                    }
                    UnreadDefinition::Pattern { pattern, .. } => {
                        if pattern.matches(name) {
                            structural = true;
                            bindings.push(definition);
                        }
                    }
                    UnreadDefinition::Unread(UnreadBinding::OwnName) => {
                        if symbol == name {
                            bindings.push(definition);
                        }
                    }
                    UnreadDefinition::Unread(UnreadBinding::AnyName) => bindings.push(definition),
                }
            }
        }
        structural |= runtime_only_bindings(db, scope)
            .any(|(_, binding)| !matches!(binding, UnreadBinding::NotAFixture))
            || class_rebinds_unseen_names(db, scope)
            || (scope.node(db).scope_kind().is_module() && {
                let unbound = unbound_fixtures(db, scope.program_file(db));
                unbound.unread.any_name
                    || unbound.unread.may_expose(name)
                    || unbound.may_rebind(name)
            });
    }
    let dynamic = !structural
        && !bindings.is_empty()
        && bindings
            .iter()
            .all(|binding| match binding_type(db, *binding) {
                // `json.loads(...) if ... else None` holds either a dynamic value or no fixture
                Type::Union(union) => union.elements(db).iter().any(Type::is_dynamic),
                ty => ty.is_dynamic(),
            });
    UnreadFixtureSource {
        binding: bindings.first().copied(),
        dynamic,
    }
}

/// returns whether pytest may find attributes on `class` that neither its body nor the bodies of
/// its bases show, which may be fixtures of any name:
///
/// ```py
/// class Base:
///     def __init_subclass__(cls):
///         cls.resource = pytest.fixture(lambda self: 1)  # added to every subclass
///
/// class Meta(type):
///     def __new__(mcs, name, bases, namespace):
///         namespace["resource"] = pytest.fixture(lambda self: 1)  # added to every instance
///         return super().__new__(mcs, name, bases, namespace)
/// ```
///
/// that is a class with a base that is not statically known, whose attributes could be anything, a
/// metaclass other than `type` or one of the standard library's, or a base other than `object` and
/// the standard library's classes that defines `__init_subclass__`. the standard library makes no
/// fixture, as [`makes_no_fixture`] says
fn class_may_gain_attributes<'db>(db: &'db dyn Db, class: ClassLiteral<'db>) -> bool {
    let is_standard_library =
        |class: ClassLiteral<'db>| super::is_standard_library(db, class.program_file(db));
    let metaclass_may_add = match class.metaclass(db) {
        Type::ClassLiteral(metaclass) => {
            !metaclass.is_known(db, KnownClass::Type) && !is_standard_library(metaclass)
        }
        _ => true,
    };
    // `type.__new__` calls the `__init_subclass__` the class inherits, never its own
    metaclass_may_add
        || class
            .iter_mro(db)
            .enumerate()
            .any(|(position, base)| match base {
                ClassBase::Dynamic(_) => true,
                base => base.into_class().is_some_and(|base| {
                    if base.is_object(db) {
                        return false;
                    }
                    let Some((base, _)) = base.static_class_literal_and_specialization(db) else {
                        return true;
                    };
                    position > 0
                        && !is_standard_library(ClassLiteral::Static(base))
                        && place_table(db, base.body_scope(db))
                            .symbol_id("__init_subclass__")
                            .is_some_and(|symbol| {
                                place_table(db, base.body_scope(db))
                                    .symbol(symbol)
                                    .is_bound()
                            })
                }),
            })
}

/// the names of the autouse fixtures `search_scope` holds, or `None` when it may hold one the model
/// does not read: a binding that may hold a fixture it does not recognise, a fixture whose
/// `autouse` is not a literal `bool`, or, for a class, attributes that it may gain at runtime (see
/// [`class_may_gain_attributes`])
///
/// a name a scope later in the search shadows is still taken, so these are the names pytest may
/// find autouse fixtures by
pub(super) fn autouse_fixtures<'db>(
    db: &'db dyn Db,
    search_scope: FixtureSearchScope<'db>,
) -> Option<Vec<Name>> {
    if let FixtureSearchScope::Class(class) = search_scope
        && class_may_gain_attributes(db, class)
    {
        return None;
    }
    let mut names = Vec::new();
    for scope in search_scope.scopes(db) {
        for name in scope_autouse_fixtures(db, scope)? {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
    }
    Some(names)
}

/// the names of the autouse fixtures one scope holds, as [`autouse_fixtures`] reads them
#[salsa::tracked(
    returns(as_deref),
    cycle_initial = |_, _, _, _| None,
    heap_size = ruff_memory_usage::heap_size,
)]
pub(super) fn scope_autouse_fixtures<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
) -> Option<Box<[Name]>> {
    let _home = super::project::HomeComputation::enter("pytest::fixtures::scope_autouse_fixtures");
    if unread_fixtures(db, scope).may_be_autouse {
        return None;
    }
    let mut names: Vec<Name> = Vec::new();
    for candidate in fixture_name_candidates(db, scope) {
        for exposure in &candidate.exposures {
            let autouse = fixture_declaration(db, exposure.fixture)
                .as_ref()
                .map(FixtureDeclaration::autouse);
            // whether the fixture exists at runtime is not asked: answering infers its body, which
            // may ask which autouse fixtures serve the tests that use it
            if matches!(autouse, Some(Autouse::No)) {
                continue;
            }
            match autouse {
                Some(Autouse::No) => {}
                Some(Autouse::Yes) => {
                    if !names.contains(&exposure.name) {
                        names.push(exposure.name.clone());
                    }
                }
                Some(Autouse::Unknown) | None => return None,
            }
        }
    }
    Some(names.into_boxed_slice())
}

/// The fixtures a scope may expose through bindings that are not recognized as declarations.
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct UnreadFixtures {
    /// Whether a fixture's public name is unknown, so that it may be any name.
    pub(super) any_name: bool,
    /// The bindings that may hold a fixture under their own name.
    pub(super) names: Box<[Name]>,
    /// the patterns of the fixtures whose names are only known to match one
    pub(super) patterns: Box<[NamePattern]>,
    /// whether one of the fixtures may be autouse: one the model does not read, or one declared
    /// with an `autouse` other than a literal `False`
    pub(super) may_be_autouse: bool,
}

impl UnreadFixtures {
    /// returns whether one of the fixtures may be exposed as `name`
    pub(super) fn may_expose(&self, name: &str) -> bool {
        self.any_name
            || self.names.iter().any(|exposed| exposed == name)
            || self.patterns.iter().any(|pattern| pattern.matches(name))
    }
}

/// What a binding that is not a recognized fixture declaration may expose.
#[derive(Clone, Copy, Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
enum UnreadBinding {
    NotAFixture,
    /// A fixture named by the binding.
    OwnName,
    /// A fixture named by the binding, unless it carries a name of its own.
    AnyName,
}

/// what a binding that is not a recognized fixture declaration, nor an alias of one, may expose:
/// nothing when its kind of definition or its type rules out a fixture object, and otherwise a
/// fixture of any name, since pytest names a fixture by the `name` its decorator gives before the
/// attribute that holds it. a value typed `Any` is one such, while a name an import that fails
/// binds is none (see [`ImportSource::Unresolved`]), and neither is a binding of pytest's own
/// modules (see [`is_pytest_own_module`]), nor an alias of names that hold none, however they are
/// declared (see [`alias_holds`])
///
/// the binding's type is what the checker sees reach it, so an alias of a binding the checker does
/// not reach may expose what that binding may, whatever its type
fn unread_binding<'db>(db: &'db dyn Db, definition: Definition<'db>) -> UnreadBinding {
    if is_pytest_own_module(db, definition.program_file(db)) {
        return UnreadBinding::NotAFixture;
    }
    match unread_binding_by_kind(db, definition) {
        UnreadBinding::NotAFixture => UnreadBinding::NotAFixture,
        _ if may_hold_fixture_object(db, definition) => UnreadBinding::AnyName,
        _ => match alias_holds(db, definition) {
            Some(AliasHolds::Unseen(binding)) => binding,
            _ => UnreadBinding::NotAFixture,
        },
    }
}

/// returns whether `file` is a module of the installed pytest distribution's own packages,
/// `_pytest` and `pytest`, as the `RECORD` of the distribution that installed it says, which
/// leaves out a module of another distribution, or of the workspace, that is named the same
///
/// pytest's own modules are taken to hold exactly the fixtures they declare. before pytest 8.4 any
/// object carrying a fixture marker is a fixture, and pytest's builtin plugins bind hundreds of
/// values, as `StashKey[int]()` and the names they import from `typing`, whose types do not show
/// that they carry none, while they are not fixtures at runtime. this is an assumption about
/// pytest's code, as the one that the standard library makes no fixture is about the standard
/// library's
fn is_pytest_own_module<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> bool {
    let Some(module) = file_to_module(db, file.resolver_file(db)) else {
        return false;
    };
    if !matches!(module.name(db).first_component(), "_pytest" | "pytest") {
        return false;
    }
    matches!(
        distribution_index(db, file.resolver_environment(db)).owners_of(db, module),
        [owner] if owner.normalized() == "pytest"
    )
}

fn unread_binding_by_kind<'db>(db: &'db dyn Db, definition: Definition<'db>) -> UnreadBinding {
    let module = parsed_module(db, definition.python_file(db)).load(db);
    match definition.kind(db) {
        // Neither a class nor a module is a fixture object.
        DefinitionKind::Class(_) | DefinitionKind::Import(_) => UnreadBinding::NotAFixture,
        // nor is a function, unless a decorator makes it one. from pytest 8.4 the decorated
        // value's type decides (see `may_hold_fixture_object`); before it, any object may carry a
        // fixture marker, but a decorator of the standard library's, pluggy's or pytest's own, other
        // than the fixture decorator, gives none to a function that has none
        DefinitionKind::Function(function) => {
            let decorators = &function.node(&module).decorator_list;
            let program = definition.program_file(db).program(db);
            let known = function_known_decorators(db, definition);
            let marks_none = || {
                decorators.iter().all(|decorator| {
                    let callee = match &decorator.expression {
                        ast::Expr::Call(call) => call.func.as_ref(),
                        expression => expression,
                    };
                    known.expression_type(callee).is_some_and(|callee| {
                        makes_no_fixture(db, definition.program_file(db), callee)
                    })
                })
            };
            // a mark, `pytest.mark.<name>` called or not, stores itself on the function and gives
            // it back, as `MarkDecorator.__call__` says. reading that off the marks keeps a test's
            // binding from being inferred whole, which infers its body and every fixture it uses
            let all_marks = || {
                let env = ProgramEnvironment::from_file(definition.program_file(db));
                decorators
                    .iter()
                    .all(|decorator| super::is_mark(db, &env, definition, decorator))
            };
            let file = definition.program_file(db);
            if decorators.is_empty()
                || all_marks()
                || decorators
                    .iter()
                    .any(|decorator| reads_failed_import(db, file, &decorator.expression))
                || (fixture_object_type(db, program).is_none() && marks_none())
            {
                UnreadBinding::NotAFixture
            } else {
                UnreadBinding::AnyName
            }
        }
        DefinitionKind::Assignment(assignment) => {
            let value = assignment.value(&module);
            if reads_failed_import(db, definition.program_file(db), value) {
                UnreadBinding::NotAFixture
            } else if let Some(unpack) = assignment.unpack() {
                let target = assignment.target(&module).range();
                unread_unpacked_value(unpack.target(db, &module), value, target)
            } else {
                unread_assigned_value(db, definition, value)
            }
        }
        DefinitionKind::AnnotatedAssignment(assignment) => match assignment.value(&module) {
            Some(value) if !reads_failed_import(db, definition.program_file(db), value) => {
                unread_assigned_value(db, definition, value)
            }
            _ => UnreadBinding::NotAFixture,
        },
        DefinitionKind::ImportFrom(_) | DefinitionKind::StarImport(_) => {
            imported_binding(db, definition, &mut FxHashSet::default())
        }
        _ => UnreadBinding::OwnName,
    }
}

/// what a name a `from ... import` binds may expose, read off the module it imports from:
///
/// ```py
/// from helpers import make_value  # a function `helpers` defines: not a fixture
/// from helpers import submodule  # a module: not a fixture
/// from helpers import computed  # bound to what a call returns: may be a fixture
/// from missing import anything  # an import that fails: not a fixture
/// ```
///
/// a name that may hold a fixture is then read by its type (see [`unread_binding`]). `visited`
/// holds the imports followed so far: a name that only a cycle of imports binds is never bound at
/// runtime
fn imported_binding<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    visited: &mut FxHashSet<Definition<'db>>,
) -> UnreadBinding {
    if !visited.insert(definition) {
        return UnreadBinding::NotAFixture;
    }
    let Some(source) = import_source(db, definition) else {
        return unread_binding(db, definition);
    };
    let (scope, symbol, imported_name) = match source {
        ImportSource::Unresolved | ImportSource::NotAFixture => return UnreadBinding::NotAFixture,
        ImportSource::Unseen => return UnreadBinding::OwnName,
        ImportSource::Bound {
            scope,
            symbol,
            name,
        } => (scope, symbol, name),
    };
    let resolution = end_of_scope_resolution(
        db,
        scope,
        use_def_map(db, scope).end_of_scope_symbol_bindings(symbol),
    );
    // the checker leaves these out of what it imports, though pytest may find them
    for (name, unreached) in runtime_only_definitions(db, scope) {
        if *name != imported_name {
            continue;
        }
        let binding = match unreached.kind(db) {
            DefinitionKind::ImportFrom(_) | DefinitionKind::StarImport(_) => {
                imported_binding(db, *unreached, visited)
            }
            _ => runtime_only_binding(db, name, *unreached).1,
        };
        if !matches!(binding, UnreadBinding::NotAFixture) {
            return UnreadBinding::OwnName;
        }
    }
    let mut binding = UnreadBinding::NotAFixture;
    for source in resolution.definitions().iter().copied() {
        if is_type_checking_only(db, source) {
            continue;
        }
        if binds_from_nested_scopes(db, source)
            || !exposures_contributed_by_definition(db, source, &imported_name).is_empty()
        {
            return UnreadBinding::OwnName;
        }
        if !matches!(
            imported_binding(db, source, visited),
            UnreadBinding::NotAFixture
        ) {
            binding = UnreadBinding::OwnName;
        }
    }
    binding
}

/// where a `from ... import` binding takes what it binds from
enum ImportSource<'db> {
    /// nowhere: its module does not resolve, or provides nothing of the name. such an import binds
    /// nothing pytest reads, since pytest fails to import the module that makes it
    Unresolved,
    /// a module, or a name of a module that only the standard library's stubs declare, neither of
    /// which holds a fixture
    NotAFixture,
    /// the bindings of `name` in the module's own scope
    Bound {
        scope: ScopeId<'db>,
        symbol: ScopedSymbolId,
        name: Name,
    },
    /// what the module provides under the name without a binding the model reads, through a
    /// module `__getattr__` or a write to its own namespace (see [`unbound_fixtures`])
    Unseen,
}

/// where the `from ... import` binding `definition` takes what it binds from, or `None` when it is
/// no such binding
///
/// `from module import name` takes the attribute the module binds, and only without one imports
/// the submodule of that name
fn import_source<'db>(db: &'db dyn Db, definition: Definition<'db>) -> Option<ImportSource<'db>> {
    let parsed = parsed_module(db, definition.python_file(db)).load(db);
    let (import, imported_name) = match definition.kind(db) {
        DefinitionKind::ImportFrom(import) => (
            import.import(&parsed),
            import.alias(&parsed).name.id.clone(),
        ),
        DefinitionKind::StarImport(import) => {
            let Some(symbol) = definition.place(db).as_symbol() else {
                return Some(ImportSource::Unseen);
            };
            (
                import.import(&parsed),
                place_table(db, definition.scope(db))
                    .symbol(symbol)
                    .name()
                    .clone(),
            )
        }
        _ => return None,
    };

    let program_file = definition.program_file(db);
    let importing_file =
        ImportingFile::File(program_file.file(db), program_file.resolver_environment(db));
    let Ok(module_name) = ModuleName::from_import_statement(db, importing_file, import) else {
        return Some(ImportSource::Unresolved);
    };
    let Some(module) = resolve_real_module(db, importing_file, &module_name).or_else(|| {
        // a module seen only through its stub binds what its stub says, save the standard
        // library's, which holds no fixture
        resolve_module(db, importing_file, &module_name).filter(|module| {
            !module
                .search_path(db)
                .is_some_and(SearchPath::is_standard_library)
        })
    }) else {
        return Some(
            if resolve_module(db, importing_file, &module_name).is_some() {
                ImportSource::NotAFixture
            } else {
                ImportSource::Unresolved
            },
        );
    };
    let submodule_resolves = || {
        ModuleName::new(&imported_name)
            .and_then(|name| resolve_module(db, importing_file, &module_name.join(&name)))
            .is_some()
    };
    // a namespace package binds nothing, and provides only its submodules
    let Some(file) = module.file(db) else {
        return Some(if submodule_resolves() {
            ImportSource::NotAFixture
        } else {
            ImportSource::Unresolved
        });
    };
    let file = ProgramFile::new(db, file, program_file.program(db));
    let scope = global_scope(db, file);
    let table = place_table(db, scope);
    if let Some(symbol) = table
        .symbol_id(&imported_name)
        .filter(|symbol| table.symbol(*symbol).is_bound())
    {
        return Some(ImportSource::Bound {
            scope,
            symbol,
            name: imported_name,
        });
    }
    if submodule_resolves() {
        return Some(ImportSource::NotAFixture);
    }
    let unbound = unbound_fixtures(db, file);
    let provides_unseen = table
        .symbol_by_name("__getattr__")
        .is_some_and(Symbol::is_bound)
        || unbound
            .written
            .iter()
            .any(|(written, _)| *written == imported_name)
        || unbound.unread.may_expose(&imported_name);
    Some(if provides_unseen {
        ImportSource::Unseen
    } else {
        ImportSource::Unresolved
    })
}

/// whether the `from ... import` binding `definition` binds nothing, as its module does not
/// resolve or provides nothing of the name (see [`ImportSource::Unresolved`])
pub(super) fn is_unresolved_import<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    // `import a.b` imports `a.b` whole, whichever of `a` or `a.b` it binds
    if let DefinitionKind::Import(import) = definition.kind(db) {
        let parsed = parsed_module(db, definition.python_file(db)).load(db);
        let file = definition.program_file(db);
        let importing_file = ImportingFile::File(file.file(db), file.resolver_environment(db));
        return ModuleName::new(&import.alias(&parsed).name.id)
            .is_none_or(|name| resolve_module(db, importing_file, &name).is_none());
    }
    matches!(
        import_source(db, definition),
        Some(ImportSource::Unresolved)
    )
}

/// whether evaluating `expression`, written in `file`, fails at runtime, so that the statement it
/// is in binds nothing: the name it starts from, which is read before anything else of it, is
/// bound there only by imports that fail
///
/// ```py
/// try:
///     from missing import Factory
///
///     random = Factory.random  # never bound: the import before it fails
/// except ImportError:
///     random = None
/// ```
fn reads_failed_import<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    expression: &ast::Expr,
) -> bool {
    let mut first = expression;
    let name = loop {
        first = match first {
            ast::Expr::Attribute(attribute) => &attribute.value,
            ast::Expr::Call(call) => &call.func,
            ast::Expr::Subscript(subscript) => &subscript.value,
            ast::Expr::Name(name) => break name,
            _ => return false,
        };
    };
    let Some(bindings) = bindings_read_by(db, file, name) else {
        return false;
    };
    // a name that may be unbound there may come from an enclosing scope or the builtins
    let mut bindings = bindings.peekable();
    bindings.peek().is_some()
        && bindings.all(|binding| match binding {
            DefinitionState::Defined(definition) => is_unresolved_import(db, definition),
            DefinitionState::Undefined | DefinitionState::Deleted => false,
        })
}

/// what the assignment `definition` of `value` may expose: what [`unread_value`] reads off
/// `value`, save that an alias of a name holds no fixture when none of the bindings it reads does
/// (see [`alias_holds`])
fn unread_assigned_value<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    value: &ast::Expr,
) -> UnreadBinding {
    if alias_holds(db, definition) == Some(AliasHolds::Nothing) {
        return UnreadBinding::NotAFixture;
    }
    unread_value(value)
}

/// the name `definition` assigns to its target as it is, `source` in `alias = source` or
/// `alias: T = source`, when it is an assignment of one name to another whose target then holds
/// exactly the value `source` held there: no unpacking, no basedpython decorator applied to the
/// value, and a module that is neither a stub nor basedpython, where an assignment to a declared
/// type may convert the value (`__into__`, `__from__`), whatever file the declaration is in
fn alias_source<'db, 'ast>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    module: &'ast ParsedModuleRef,
) -> Option<&'ast ast::ExprName> {
    let file = definition.file(db);
    if file.is_stub(db) || file.source_type(db).is_basedpython() {
        return None;
    }
    let (target, value) = match definition.kind(db) {
        DefinitionKind::Assignment(assignment)
            if assignment.unpack().is_none() && assignment.decorators(module).is_empty() =>
        {
            (assignment.target(module), assignment.value(module))
        }
        DefinitionKind::AnnotatedAssignment(assignment)
            if assignment.decorators(module).is_empty() =>
        {
            (assignment.target(module), assignment.value(module)?)
        }
        _ => return None,
    };
    if !target.is_name_expr() {
        return None;
    }
    value.as_name_expr()
}

/// what an alias (see [`alias_source`]) may hold, read off the bindings of its source
#[derive(Clone, Copy, Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
enum AliasHolds {
    /// no fixture: no binding of the source that may reach the alias holds one
    Nothing,
    /// what the alias's type allows: each binding of the source that may reach the alias where
    /// pytest runs is one the checker infers it from
    Typed,
    /// what the alias's type allows, or what this says, which a binding of the source may expose
    /// that the checker does not reach, and so leaves out of the alias's type
    Unseen(UnreadBinding),
}

/// what the alias `definition` (see [`alias_source`]) may hold, or `None` when it is no alias.
/// the alias holds the value one of its source's bindings bound, whatever its source is declared
/// as, so it holds no fixture when none of them does
///
/// ```py
/// _hidden: Any = None
/// exposed = _hidden  # holds `None`, which no declaration changes
///
/// if TYPE_CHECKING:
///     _typed = None
/// else:
///     _typed = make_fixture()
/// also_exposed = _typed  # holds what pytest finds, which is not the checker's `None`
/// ```
///
/// the source's bindings are those that reach the alias, an alias among them standing for its own
/// source's, and each binding of the source's name that the checker does not reach and that may
/// run where pytest runs (see [`runtime_only_definitions`]), wherever it is, since the checker
/// leaves out what follows `if not TYPE_CHECKING:` when it reads which bindings reach a name. a
/// binding only a type checker runs binds nothing. a source that may be unbound there is read from
/// an enclosing scope or the builtins, which this does not follow, so its alias may hold what its
/// type allows
///
/// the aliases of one scope that one reads are walked here, so aliases that read each other in a
/// cycle, as `value = value` in a loop does, meet no cycle of this query. reading a binding that
/// is no alias may still read this alias, as inferring a type may, and so may an import, as `x = y`
/// in `m1` after `from m2 import y` does where `m2` binds `y = x` after `from m1 import x`. a
/// fixture of any name is the safe start of that fixpoint, which leaves such a cycle holding what
/// its type allows
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| Some(AliasHolds::Unseen(UnreadBinding::AnyName)),
    heap_size = ruff_memory_usage::heap_size
)]
fn alias_holds<'db>(db: &'db dyn Db, definition: Definition<'db>) -> Option<AliasHolds> {
    let _home = super::project::HomeComputation::enter("pytest::fixtures::alias_holds");
    let file = definition.program_file(db);
    let module = parsed_module(db, file.python_file(db)).load(db);
    alias_source(db, definition, &module)?;
    let mut runtime_only: FxHashMap<&Name, Vec<Definition<'db>>> = FxHashMap::default();
    for (name, unreached) in runtime_only_definitions(db, definition.scope(db)) {
        runtime_only.entry(name).or_default().push(*unreached);
    }
    let unreached: FxHashSet<Definition<'db>> = runtime_only.values().flatten().copied().collect();
    // the checker records no bindings for a read it does not reach
    if unreached.contains(&definition) {
        return Some(AliasHolds::Unseen(UnreadBinding::AnyName));
    }
    let mut holds = AliasHolds::Nothing;
    let mut own_name_unseen = false;
    let mut visited = FxHashSet::default();
    let mut pending = vec![definition];
    while let Some(alias) = pending.pop() {
        if !visited.insert(alias) {
            continue;
        }
        let Some(source) = alias_source(db, alias, &module) else {
            continue;
        };
        let Some(reached) = bindings_read_by(db, file, source)
            .and_then(|bindings| binding_definitions(db, bindings))
        else {
            holds = AliasHolds::Typed;
            continue;
        };
        let unseen = runtime_only.get(&source.id).into_iter().flatten().copied();
        for binding in reached.into_iter().chain(unseen) {
            if is_type_checking_only(db, binding) {
                continue;
            }
            if unreached.contains(&binding) {
                match runtime_only_binding(db, &source.id, binding).1 {
                    UnreadBinding::NotAFixture => {}
                    UnreadBinding::OwnName => own_name_unseen = true,
                    UnreadBinding::AnyName => {
                        return Some(AliasHolds::Unseen(UnreadBinding::AnyName));
                    }
                }
            } else if binds_from_nested_scopes(db, binding)
                || fixture_declaration(db, binding).is_some()
                || !exposures_contributed_by_definition(db, binding, &source.id).is_empty()
            {
                holds = AliasHolds::Typed;
            } else if alias_source(db, binding, &module).is_some() {
                pending.push(binding);
            } else if !matches!(unread_binding(db, binding), UnreadBinding::NotAFixture) {
                holds = AliasHolds::Typed;
            }
        }
    }
    Some(if own_name_unseen {
        AliasHolds::Unseen(UnreadBinding::OwnName)
    } else {
        holds
    })
}

/// returns whether `definition` stands for the writes nested scopes make to a name, whose type
/// leaves out those the checker does not reach:
///
/// ```py
/// def set_up() -> None:
///     global _held
///     if not TYPE_CHECKING:
///         _held = helpers.given
/// ```
fn binds_from_nested_scopes(db: &dyn Db, definition: Definition<'_>) -> bool {
    matches!(definition.kind(db), DefinitionKind::NestedBindings(_))
}

/// the definitions `bindings` stand for, each loop header standing for the bindings that reach its
/// loop's back edge, or `None` when one of them leaves the name unbound
///
/// unlike [`DefinitionResolution`], this keeps the bindings the checker does not reach, which may
/// run where pytest runs (see [`runtime_only_bindings`])
fn binding_definitions<'db>(
    db: &'db dyn Db,
    bindings: impl Iterator<Item = DefinitionState<'db>>,
) -> Option<Vec<Definition<'db>>> {
    let mut pending: Vec<DefinitionState<'db>> = bindings.collect();
    let mut headers = FxHashSet::default();
    let mut definitions = Vec::new();
    while let Some(binding) = pending.pop() {
        let DefinitionState::Defined(definition) = binding else {
            return None;
        };
        if let DefinitionKind::LoopHeader(header) = definition.kind(db) {
            if headers.insert(definition) {
                let use_def = use_def_map(db, definition.scope(db));
                pending.extend(
                    use_def
                        .loop_header(header.loop_header_id())
                        .bindings_for_place(header.place())
                        .map(|live| use_def.definition(live.binding())),
                );
            }
        } else if !definitions.contains(&definition) {
            definitions.push(definition);
        }
    }
    Some(definitions)
}

/// the bindings a read of `name`, written in `file`, may see, or `None` when it is not a read the
/// semantic index records
fn bindings_read_by<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: &ast::ExprName,
) -> Option<impl Iterator<Item = DefinitionState<'db>>> {
    let scope = semantic_index(db, file).try_expression_scope_id(&ast::ExprRef::Name(name))?;
    let use_id = try_scoped_use_id(db, file, ast::ExprRef::Name(name))?;
    Some(
        use_def_map(db, scope.to_scope_id(db, file))
            .bindings_at_use(use_id)
            .map(|binding| binding.binding),
    )
}

/// what the name at `name` may expose, which unpacking `value` into `targets` binds: what
/// [`unread_value`] reads off the element a tuple or list display gives it
///
/// ```py
/// _held, _count = helpers.given, 1  # `_held` is what `helpers.given` is, not a tuple
/// ```
fn unread_unpacked_value(targets: &ast::Expr, value: &ast::Expr, name: TextRange) -> UnreadBinding {
    if targets.range() == name {
        return unread_value(value);
    }
    // the elements of a string or of bytes are strings or integers
    if value.is_literal_expr() || value.is_f_string_expr() {
        return UnreadBinding::NotAFixture;
    }
    // an element that cannot be told apart is read as what it is taken from, save that a display
    // holds no fixture itself while its elements may
    let undecided = match unread_value(value) {
        UnreadBinding::NotAFixture => UnreadBinding::OwnName,
        binding => binding,
    };
    let (
        ast::Expr::Tuple(ast::ExprTuple { elts: targets, .. })
        | ast::Expr::List(ast::ExprList { elts: targets, .. }),
        ast::Expr::Tuple(ast::ExprTuple { elts: values, .. })
        | ast::Expr::List(ast::ExprList { elts: values, .. }),
    ) = (targets, value)
    else {
        return undecided;
    };
    let Some(position) = targets
        .iter()
        .position(|target| target.range().contains_range(name))
    else {
        return undecided;
    };
    let target = &targets[position];
    if let ast::Expr::Starred(starred) = target {
        // a starred name is bound to a new list
        return if starred.value.range() == name {
            UnreadBinding::NotAFixture
        } else {
            undecided
        };
    }
    if values.iter().any(ast::Expr::is_starred_expr) {
        return undecided;
    }
    // a target after a starred one is given the element as far from the end as it is
    let element = if targets[..position].iter().any(ast::Expr::is_starred_expr) {
        values.iter().rev().nth(targets.len() - 1 - position)
    } else {
        values.get(position)
    };
    element.map_or(undecided, |element| {
        unread_unpacked_value(target, element, name)
    })
}

fn unread_value(value: &ast::Expr) -> UnreadBinding {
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
        | ast::Expr::Lambda(_) => UnreadBinding::NotAFixture,
        // what a call gives back is decided by its type (see `may_hold_fixture_object`), whatever
        // is called: `getattr`, `copy.copy` and `cast` give back what they are given
        ast::Expr::Call(_) => UnreadBinding::AnyName,
        _ => UnreadBinding::OwnName,
    }
}

/// Returns whether calling `callee` cannot make a fixture, because it comes from the standard
/// library, from pluggy, or is an object of pytest's other than the fixture decorator.
fn makes_no_fixture<'db>(db: &'db dyn Db, file: ProgramFile<'db>, callee: Type<'db>) -> bool {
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
        Type::SubclassOf(subclass) => {
            let environment = ProgramEnvironment::from_file(file);
            match subclass.subclass_of().into_class(db, &environment) {
                Some(class) => class.class_literal(db).program_file(db),
                None => return false,
            }
        }
        Type::BoundMethod(method) => match method.function(db) {
            Some(function) => function.program_file(db),
            None => return false,
        },
        Type::NominalInstance(instance) => {
            let environment = ProgramEnvironment::from_file(file);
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
    super::is_standard_library(db, file)
        || matches!(module.name(db).first_component(), "pluggy" | "_pytest")
}

/// the bindings of a module's scope that expose a fixture as `name`, with only the exposures that
/// may exist at runtime: the candidates [`fixture_name_candidates`] finds, of which only the
/// bindings whose syntax may give the name are read (see [`names`])
///
/// answering infers each such fixture, and under inferred signatures a fixture's body asks which
/// fixture its parameters resolve to, so fixtures of one module that request each other meet in a
/// cycle. no fixtures is the right thing to start that fixpoint from: a fixture whose own signature
/// is still being computed cannot yet say what it provides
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
    let _home =
        super::project::HomeComputation::enter("pytest::fixtures::module_fixture_candidates");
    let file = scope.program_file(db);
    // a stub's binding exposes what its runtime module's does, which its own syntax does not show
    if file.file(db).is_stub(db) {
        return fixture_name_candidates(db, scope)
            .iter()
            .filter_map(|candidate| candidate_named(db, candidate, &name))
            .collect();
    }

    // the candidates `fixture_name_candidates` finds, in the same order, of only the symbols whose
    // syntax may expose a fixture as `name`: `name` itself, the ones a string literal gives it, and
    // the ones whose name only inference reads, which are read once for every name
    let table = place_table(db, scope);
    let use_def = use_def_map(db, scope);
    let index = names::module_fixture_names(db, file);
    let written = unbound_fixtures(db, file)
        .written
        .iter()
        .filter(|(written, _)| *written == name)
        .map(|(written, fixture)| FixtureNameCandidate {
            name: written.clone(),
            exposures: Box::new([FixtureExposure {
                name: written.clone(),
                local_binding: *fixture,
                fixture: *fixture,
                source_binding: None,
            }]),
        })
        .filter_map(|candidate| candidate_named(db, &candidate, &name));
    let named = std::iter::once(&name)
        .chain(index.literally_giving(&name))
        .filter(|symbol| !index.is_computed(symbol))
        .filter_map(|symbol| table.symbol_id(symbol))
        .filter_map(|symbol| {
            let candidate = symbol_fixture_candidate(db, scope, table, use_def, symbol);
            Some((symbol.as_u32(), candidate_named(db, &candidate, &name)?))
        });
    let computed = computed_name_candidates(db, scope)
        .iter()
        .filter_map(|(symbol, candidate)| Some((*symbol, candidate_named(db, candidate, &name)?)));
    let mut bound: Vec<_> = named.chain(computed).collect();
    bound.sort_unstable_by_key(|(symbol, _)| *symbol);
    bound.dedup_by_key(|(symbol, _)| *symbol);
    written
        .chain(bound.into_iter().map(|(_, candidate)| candidate))
        .collect()
}

/// the candidate [`fixture_name_candidates`] makes of the end-of-scope bindings of `symbol`
fn symbol_fixture_candidate<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    table: &'db PlaceTable,
    use_def: &'db UseDefMap<'db>,
    symbol: ScopedSymbolId,
) -> FixtureNameCandidate<'db> {
    let name = table.symbol(symbol).name();
    let resolution =
        end_of_scope_resolution(db, scope, use_def.end_of_scope_symbol_bindings(symbol));
    FixtureNameCandidate {
        name: name.clone(),
        exposures: fixture_exposures_from_symbol_definitions(db, name, resolution.definitions())
            .into_boxed_slice(),
    }
}

/// the candidates [`fixture_name_candidates`] makes of the symbols of the module scope `scope`
/// whose fixtures may be given a name only inference reads (see [`names`]), which every lookup of
/// the scope asks, each with the index of its symbol, which orders them as that function does
///
/// as for [`fixture_name_candidates`], no candidates is the fixpoint's start
#[salsa::tracked(
    returns(deref),
    cycle_initial = |_, _, _, _| Box::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn computed_name_candidates<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
) -> Box<[(u32, FixtureNameCandidate<'db>)]> {
    let _home =
        super::project::HomeComputation::enter("pytest::fixtures::computed_name_candidates");
    let table = place_table(db, scope);
    let use_def = use_def_map(db, scope);
    names::module_fixture_names(db, scope.program_file(db))
        .computed()
        .iter()
        .filter_map(|symbol| table.symbol_id(symbol))
        .map(|symbol| {
            let candidate = symbol_fixture_candidate(db, scope, table, use_def, symbol);
            (symbol.as_u32(), candidate)
        })
        .collect()
}

/// `candidate` with only its exposures as `name` that may exist at runtime, `None` without any
fn candidate_named<'db>(
    db: &'db dyn Db,
    candidate: &FixtureNameCandidate<'db>,
    name: &Name,
) -> Option<FixtureNameCandidate<'db>> {
    let exposures: Box<[FixtureExposure<'db>]> = candidate
        .exposures
        .iter()
        .filter(|exposure| exposure.name == *name && exposure_may_exist_at_runtime(db, exposure))
        .cloned()
        .collect();
    (!exposures.is_empty()).then(|| FixtureNameCandidate {
        name: candidate.name.clone(),
        exposures,
    })
}

/// returns whether the value `definition` binds may be an object pytest takes for a fixture, as
/// far as its type says
///
/// from pytest 8.4.0, `FixtureManager.parsefactories` registers an attribute as a fixture only when
/// `type(value) is FixtureFunctionDefinition`, and only `pytest.fixture` makes one, so a value whose
/// type is disjoint from exactly that class is not a fixture:
///
/// ```py
/// from typing import Literal  # a special form
/// from pathlib import Path  # a class
/// ScopeName = Literal["session", "function"]  # a type alias
/// _T = TypeVar("_T")  # a type variable
/// LOCK_TIMEOUT = 60 * 60  # an `int`
/// ```
///
/// before 8.4.0 pytest takes any object whose `_pytestfixturefunction` attribute holds a fixture
/// marker, and most objects can be given an attribute at runtime, so with an earlier or unknown
/// version every value may be one, but a value typed as a particular module, whatever binds it, is
/// one only where that module may carry the attribute (see [`module_may_carry_fixture_marker`]):
///
/// ```py
/// json = pytest.importorskip("json")  # `<module 'json'>`, which carries none
/// ```
///
/// pytest reads a class's attribute from the class (`safe_getattr(holderobj_tp, name)`), through
/// the descriptor protocol, so the value a class binds is taken as its `__get__` returns it with no
/// instance:
///
/// ```py
/// class TestGroup:
///     resource = staticmethod(make_resource)  # the fixture `make_resource`, under `resource`
/// ```
///
/// inferring the binding may infer the body of a fixture whose parameters are looked up among the
/// bindings of this very module, as in `alias = fixture` where `fixture` requests `alias`, so the
/// two meet in a cycle. a value that may be a fixture is the right thing to start that fixpoint
/// from: it only leaves requests unreported
#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| true)]
fn may_hold_fixture_object<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    let _home = super::project::HomeComputation::enter("pytest::fixtures::may_hold_fixture_object");
    let program = definition.program_file(db).program(db);
    let fixture_object = fixture_object_type(db, program);
    // before 8.4 a function's decorators decide (see `unread_binding_by_kind`), and its binding is
    // not inferred, which may infer its body
    if fixture_object.is_none() && matches!(definition.kind(db), DefinitionKind::Function(_)) {
        return true;
    }
    let mut value = binding_type(db, definition);
    let Some(fixture_object) = fixture_object else {
        let file = definition.program_file(db);
        let may_carry_marker = |value: Type<'db>| match value {
            Type::ModuleLiteral(module) => {
                module_may_carry_fixture_marker(db, file, module.module(db))
            }
            _ => true,
        };
        return match value {
            Type::Union(union) => union.elements(db).iter().copied().any(may_carry_marker),
            value => may_carry_marker(value),
        };
    };
    let env = ProgramEnvironment::from_definition(definition);
    let index = semantic_index(db, definition.program_file(db));
    if let Some(class_ref) = index.scope(definition.file_scope(db)).node().as_class() {
        let Some(class) = original_class_type(db, index.expect_single_definition(db, class_ref))
        else {
            return true;
        };
        value = match value.try_call_dunder_get(db, &env, None, Type::ClassLiteral(class)) {
            Ok(Some(got)) => got.return_type,
            Ok(None) => value,
            Err(error) => error.fallback().return_type,
        };
    }
    // pytest takes an attribute for a fixture only when its type is exactly the fixture class, which
    // the value may have only where that class's instances are among the values its type allows
    fixture_object.is_assignable_to(db, &env, value)
}

/// returns whether pytest before 8.4, reading `_pytestfixturefunction` off the module `module`
/// imported in `file` (`getfixturemarker`), may find something: what the module binds or writes to
/// its own namespace under that name, or what a module `__getattr__` or a class assigned to its
/// `__class__` answers. the module is the one that runs, as [`import_source`] reads it, and a
/// namespace package binds nothing
fn module_may_carry_fixture_marker<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    module: Module<'db>,
) -> bool {
    let importing_file = ImportingFile::File(file.file(db), file.resolver_environment(db));
    let module = resolve_real_module(db, importing_file, module.name(db)).unwrap_or(module);
    let Some(module_file) = module.file(db) else {
        return false;
    };
    let module_file = ProgramFile::new(db, module_file, file.program(db));
    let table = place_table(db, global_scope(db, module_file));
    let unbound = unbound_fixtures(db, module_file);
    ["_pytestfixturefunction", "__getattr__", "__class__"]
        .into_iter()
        .map(Name::new_static)
        .any(|name| {
            table.symbol_by_name(&name).is_some_and(Symbol::is_bound)
                || unbound.unread.may_expose(&name)
                || unbound.may_rebind(&name)
                || unbound.written.iter().any(|(written, _)| *written == name)
        })
}

/// the type of the objects the installed pytest takes for fixtures,
/// `final FixtureFunctionDefinition`, when it is 8.4.0 or later: see [`may_hold_fixture_object`]
#[salsa::tracked(returns(copy), heap_size = ruff_memory_usage::heap_size)]
fn fixture_object_type<'db>(db: &'db dyn Db, program: Program<'db>) -> Option<Type<'db>> {
    let _home = super::project::HomeComputation::enter("pytest::fixtures::fixture_object_type");
    if !installed_pytest_decides_fixtures_by_type(db, program) {
        return None;
    }
    let env = ProgramEnvironment::from_program(program);
    let Type::ClassLiteral(class) = known_module_symbol(
        db,
        &env,
        KnownModule::PytestFixtures,
        "FixtureFunctionDefinition",
    )
    .place
    .ignore_possibly_undefined()?
    else {
        return None;
    };
    let instance = Type::ClassLiteral(class).to_instance_approximation(db, &env)?;
    Some(RestrictedType::from_type_expression(
        db,
        &env,
        TypeModifier::Final,
        instance,
    ))
}

/// returns whether the installed pytest is 8.4.0 or later (see [`installed_pytest_version`])
fn installed_pytest_decides_fixtures_by_type<'db>(db: &'db dyn Db, program: Program<'db>) -> bool {
    installed_pytest_version(db, program).is_some_and(|version| version.is_at_least(8, 4))
}

/// the version of a pytest release, as its `version_tuple` records it
#[derive(Debug, Clone, Copy, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct PytestVersion {
    major: u64,
    minor: u64,
    patch: u64,
    /// whether more follows the three numbers: `(8, 4, 0, "rc1")` is a pre-release of 8.4.0,
    /// while `(8, 4, 1, "dev2")` comes after it
    labelled: bool,
}

impl PytestVersion {
    /// whether this is release `major.minor.0` or a later one
    pub(super) fn is_at_least(self, major: u64, minor: u64) -> bool {
        (self.major, self.minor) > (major, minor)
            || ((self.major, self.minor) == (major, minor) && (self.patch > 0 || !self.labelled))
    }

    /// whether this has what release `major.minor.0` brought, or `None` for a pre-release of it,
    /// which may have been made before or after the change
    pub(super) fn has_change_of(self, major: u64, minor: u64) -> Option<bool> {
        let pre_release =
            (self.major, self.minor, self.patch) == (major, minor, 0) && self.labelled;
        (!pre_release).then(|| self.is_at_least(major, minor))
    }
}

/// the version of the pytest installed in `program`'s environment, read off the `version_tuple`
/// its `_pytest._version` module records, which is where `pytest.__version__` comes from:
///
/// ```py
/// __version_tuple__ = version_tuple = (9, 2, 0)
/// ```
///
/// `None` when no pytest is installed, or its version is not a literal tuple
#[salsa::tracked(returns(copy), heap_size = ruff_memory_usage::heap_size)]
pub(super) fn installed_pytest_version<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> Option<PytestVersion> {
    let _home =
        super::project::HomeComputation::enter("pytest::fixtures::installed_pytest_version");
    let module = resolve_real_module_confident(
        db,
        program.resolver_environment(db),
        &KnownModule::PytestVersion.name(),
    )
    .filter(|module| module.is_known(db, KnownModule::PytestVersion))?;
    let file = program.program_file(db, module.file(db)?);
    let definition = end_of_scope_definition(db, file, "version_tuple")?;
    let DefinitionKind::Assignment(assignment) = definition.kind(db) else {
        return None;
    };
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let ast::Expr::Tuple(tuple) = assignment.value(&parsed) else {
        return None;
    };
    let number = |element: Option<&ast::Expr>| match element? {
        ast::Expr::NumberLiteral(ast::ExprNumberLiteral {
            value: ast::Number::Int(int),
            ..
        }) => int.as_u64(),
        _ => None,
    };
    Some(PytestVersion {
        major: number(tuple.elts.first())?,
        minor: number(tuple.elts.get(1))?,
        patch: number(tuple.elts.get(2))?,
        labelled: tuple.elts.len() > 3,
    })
}

/// finds the fixtures a module may hold that no binding of its scope declares, under the names
/// they may be exposed by
///
/// pytest takes every attribute of the module that holds a fixture, however it came to hold it,
/// and names the fixture by its decorator's `name`, or else by the attribute. so these are:
///
/// - the fixtures declared in the module's functions, which a call of those functions may make
///   attributes of the module, each under the name it is given, or any when it is given none:
///
///   ```py
///   def _make_runner(scope):
///       @pytest.fixture(scope=scope, name=f"_{scope}_runner")
///       def runner(): ...
///
///       return runner
///
///   for scope in ("function", "session"):
///       globals()[f"_{scope}_runner"] = _make_runner(scope)  # what `_make_runner` declares
///   ```
///
/// - what the module writes to its own namespace without a binding, under the name it writes:
///
///   ```py
///   setattr(sys.modules[__name__], "resource", pytest.fixture(make))  # named `resource`
///   ```
///
///   that is a write through `globals()`, `vars()` or, in its own scope, `locals()`, through an
///   attribute or `setattr` of the module's own object (see [`OwnModule`]) or, in its own scope, of
///   one of its classes. a name spelled as a literal or an f-string is read, and any other may be
///   anything. so may the name the value written carries, unless the write makes it or a function
///   of the module returns it. a namespace passed on, or written through other than a subscript,
///   may get any name, as may the module's own object passed on, and `exec` and `eval` run without a
///   namespace of their own:
///
///   ```py
///   register_fixtures(sys.modules[__name__])  # may set any attribute of the module
///   ```
///
///   handing the object to a builtin such as `print`, to `inspect` or to `mock.patch` is reading it.
///   so is handing it on in the body of a test or fixture, which runs once pytest has read the
///   fixtures of every module
///
///   writes to the module from code it does not hand its own object to are not read
///
/// - the names a module `__getattr__` answers for: pytest asks for those `__dir__` lists, so a
///   module that binds both may hold anything
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| UnboundFixtures::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn unbound_fixtures<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> UnboundFixtures<'db> {
    #[expect(
        clippy::struct_excessive_bools,
        reason = "each flag is a separate fact about the code visited"
    )]
    struct Unbound<'db, 'a> {
        db: &'db dyn Db,
        file: ProgramFile<'db>,
        index: &'a ty_python_core::SemanticIndex<'db>,
        /// the module's own scope
        scope: ScopeId<'db>,
        /// whether the code visited is in a function or lambda
        in_function: bool,
        /// whether the code visited is in a function, lambda or class body, rather than the
        /// module's own scope
        nested: bool,
        /// whether the code visited is directly in a class body, whose names other code reaches as
        /// attributes of the class
        in_class_body: bool,
        /// whether the code visited is in the body of a test or fixture
        runs_after_collection: bool,
        own_module: OwnModule<'db, 'a>,
        /// the names of the classes and functions the module's own scope defines
        classes: FxHashSet<&'a str>,
        functions: FxHashSet<&'a str>,
        found: UnreadFixtures,
        written: Vec<(Name, Definition<'db>)>,
        /// whether a write may rebind any attribute of the module
        rebinds_any: bool,
        /// the patterns of the names of the attributes a write may rebind
        rebound_patterns: Vec<NamePattern>,
        /// the ranges of the statements of the module's own scope, outside any compound statement
        top_level: FxHashSet<TextRange>,
        /// whether the statement visited is one of `top_level`
        in_top_level_statement: bool,
        /// how many times each literal name is written to or deleted from the namespace
        key_writes: FxHashMap<Name, usize>,
    }

    impl<'db, 'a> Unbound<'db, 'a> {
        /// takes note of a fixture that may be exposed as `name`, and may be autouse
        fn name(&mut self, name: FixtureName, autouse: bool) {
            self.found.may_be_autouse |= autouse;
            match name {
                FixtureName::Default | FixtureName::Unknown => self.found.any_name = true,
                FixtureName::Explicit { name, .. } => {
                    if !self.found.names.contains(&name) {
                        let mut names = std::mem::take(&mut self.found.names).into_vec();
                        names.push(name);
                        self.found.names = names.into_boxed_slice();
                    }
                }
                FixtureName::Pattern(pattern) => {
                    if !self.found.patterns.contains(&pattern) {
                        let mut patterns = std::mem::take(&mut self.found.patterns).into_vec();
                        patterns.push(pattern);
                        self.found.patterns = patterns.into_boxed_slice();
                    }
                }
            }
        }

        /// takes note of what a binding in a function declares, which a call of the function may
        /// make an attribute of the module by any name, unless its decorator names it
        fn declares(&mut self, definition: Option<Definition<'db>>) {
            let Some(declaration) =
                definition.and_then(|definition| fixture_declaration(self.db, definition).as_ref())
            else {
                return;
            };
            let name = match &declaration.name {
                FixtureName::Default | FixtureName::Unknown => FixtureName::Unknown,
                FixtureName::Explicit { name, .. } => FixtureName::Explicit {
                    name: name.clone(),
                    range: None,
                },
                FixtureName::Pattern(pattern) => FixtureName::Pattern(pattern.clone()),
            };
            self.name(name, declaration.autouse != Autouse::No);
        }

        /// whether `callee` may be the builtin `builtin` (see [`super::marks::may_be_builtin`])
        fn is_builtin(&self, callee: &ast::Expr, builtin: &str) -> bool {
            super::marks::names_builtin(self.db, self.file, callee, builtin)
        }

        /// whether `expression` calls the builtin `globals`, `vars` or, in the module's own scope,
        /// `locals`, with no argument, which gives the module's namespace
        fn is_namespace(&self, expression: &ast::Expr) -> bool {
            let ast::Expr::Call(call) = expression else {
                return false;
            };
            // `vars()` is `locals()`, the namespace of a class body in one
            call.arguments.is_empty()
                && (self.is_builtin(&call.func, "globals")
                    || (!self.nested
                        && (self.is_builtin(&call.func, "locals")
                            || self.is_builtin(&call.func, "vars"))))
        }

        /// whether `target` may be the module, or in the module's own scope one of its classes
        fn may_be_module_or_class(&self, target: &ast::Expr) -> bool {
            self.own_module.may_be(target)
                || matches!(target, ast::Expr::Name(name)
                    if !self.nested && self.classes.contains(name.id.as_str()))
        }

        /// takes note of a write that may bind any attribute of the module to any fixture
        fn writes_anything(&mut self) {
            self.rebinds_any = true;
            self.name(FixtureName::Unknown, true);
        }

        /// visits `expression` where its value is only read, which passes the module's own object
        /// on to nothing
        fn visit_read(&mut self, expression: &'a ast::Expr) {
            if let ast::Expr::BoolOp(operation) = expression {
                for value in &operation.values {
                    self.visit_read(value);
                }
                return;
            }
            if !self.own_module.may_be(expression) {
                self.visit_expr(expression);
                return;
            }
            match expression {
                ast::Expr::Subscript(subscript) => self.visit_expr(&subscript.slice),
                ast::Expr::Call(call) => self.visit_arguments(&call.arguments),
                ast::Expr::Named(named) => self.visit_read(&named.value),
                _ => {}
            }
        }

        /// returns whether a call of `callee` with the module's own object only reads it: one of
        /// [`READING_BUILTINS`], a function of `inspect` other than `unwrap`, which gives back what
        /// it is given, or a method of `mock.patch`, which undoes what it sets
        fn only_reads(&self, callee: &ast::Expr) -> bool {
            if let ast::Expr::Name(name) = callee
                && READING_BUILTINS.contains(&name.id.as_str())
                && self.is_builtin(callee, &name.id)
            {
                return true;
            }
            let is_global_of = |expression: &ast::Expr, module: KnownModule, name: &str| {
                super::nodes::may_be_module_global(self.db, self.file, expression, module, name)
            };
            let mut root = callee;
            while let ast::Expr::Attribute(attribute) = root {
                root = &attribute.value;
            }
            // what a function around the call binds the name to is not resolved
            if !matches!(root, ast::Expr::Name(name)
                if self.own_module.enclosing_bindings(name).is_none())
            {
                return false;
            }
            if let ast::Expr::Attribute(method) = callee
                && is_global_of(&method.value, KnownModule::UnittestMock, "patch")
            {
                return true;
            }
            let values = super::nodes::resolved_values(
                self.db,
                self.scope,
                callee,
                &mut FxHashSet::default(),
            );
            !values.is_empty()
                && values.iter().all(|value| {
                    matches!(value, super::nodes::Resolved::Definition(definition)
                        if matches!(definition.kind(self.db), DefinitionKind::Function(_))
                            && file_to_module(
                                self.db,
                                definition.program_file(self.db).resolver_file(self.db),
                            )
                            .is_some_and(|module| module.is_known(self.db, KnownModule::Inspect)))
                })
                && !is_global_of(callee, KnownModule::Inspect, "unwrap")
        }

        /// returns whether the body of `function`, written in the module's own scope or in a class
        /// body, runs only once pytest has read the fixtures of every module: that of a fixture, or
        /// of a function pytest collects by its name and the module does not use itself, by calling
        /// it or by handing it on. python calls a method such as `__init__` by itself
        fn runs_after_collection(&self, function: &ast::StmtFunctionDef) -> bool {
            if self
                .index
                .try_definition(self.db, function)
                .is_some_and(|definition| fixture_declaration(self.db, definition).is_some())
            {
                return true;
            }
            let conventions = super::collection::collection_conventions(self.db, self.file);
            !self.in_function
                && !self.own_module.used.contains(function.name.as_str())
                && !is_dunder(&function.name)
                && conventions.collects_function_name(&function.name)
                && conventions.collects_file(self.db, self.file)
        }

        /// visits the test of an `if` statement, which only reads what it tests, unless it is
        /// `if let pattern := test`, whose pattern may bind it
        fn visit_test(&mut self, pattern: Option<&'a ast::Pattern>, test: &'a ast::Expr) {
            match pattern {
                Some(pattern) => {
                    self.visit_pattern(pattern);
                    self.visit_expr(test);
                }
                None => self.visit_read(test),
            }
        }

        /// visits `value`, assigned to `targets`. the uses of a name are read where they are,
        /// unless it is a name of a class body, or one bound to either operand of `and` or `or`,
        /// which [`OwnModule`] does not follow
        fn visit_assigned(&mut self, targets: &[ast::Expr], value: &'a ast::Expr) {
            if !self.in_class_body
                && !value.is_bool_op_expr()
                && targets.iter().all(ast::Expr::is_name_expr)
            {
                self.visit_read(value);
            } else {
                self.visit_expr(value);
            }
        }

        /// takes note of `value` written to the attribute `key` names
        ///
        /// a fixture's own name outranks the attribute's. what the value may carry is read only
        /// when the write makes it, or when a function of the module returns it, whose own
        /// declarations are found where they are
        fn writes(&mut self, key: FixtureName, value: Option<&ast::Expr>) {
            self.note_key(&key);
            match &key {
                FixtureName::Explicit { .. } => {}
                FixtureName::Pattern(pattern) => self.rebound_patterns.push(pattern.clone()),
                FixtureName::Default | FixtureName::Unknown => self.rebinds_any = true,
            }
            // a literal is no fixture, but a string may name a plugin that has some
            if value.is_some_and(|value| {
                value.is_literal_expr()
                    && (!value.is_string_literal_expr()
                        || matches!(&key, FixtureName::Explicit { name, .. }
                            if name != "pytest_plugins"))
            }) {
                return;
            }
            if let Some(application) =
                value.and_then(|value| fixture_application(self.db, self.file, value))
            {
                let autouse = application.autouse != Autouse::No;
                match application.name {
                    FixtureName::Default => self.name(key, autouse),
                    name => self.name(name, autouse),
                }
                return;
            }
            // a fixture the module declares, written again under another name
            if let Some(ast::Expr::Name(source)) = value {
                let declared: Vec<(FixtureName, bool, Definition<'db>)> =
                    exposures_read_by(self.db, self.file, source)
                        .iter()
                        .filter_map(|exposure| {
                            let declaration =
                                fixture_declaration(self.db, exposure.fixture).as_ref()?;
                            Some((
                                declaration.name.clone(),
                                declaration.autouse != Autouse::No,
                                exposure.fixture,
                            ))
                        })
                        .collect();
                if !declared.is_empty() {
                    for (name, autouse, fixture) in declared {
                        // one its decorator does not name is found by the name written. a write in
                        // the module's own scope, outside any compound statement, certainly makes
                        // it, which is read once nothing else may bind the name (see `written`)
                        match (name, &key) {
                            (FixtureName::Default, FixtureName::Explicit { name, .. })
                                if !self.nested && self.in_top_level_statement && !autouse =>
                            {
                                self.written.push((name.clone(), fixture));
                                self.name(key.clone(), false);
                            }
                            (FixtureName::Default, _) => self.name(key.clone(), autouse),
                            (name, _) => self.name(name, autouse),
                        }
                    }
                    return;
                }
            }
            let returned_by_function = value.is_some_and(|value| {
                matches!(value, ast::Expr::Call(call)
                    if matches!(call.func.as_ref(), ast::Expr::Name(name)
                        if self.functions.contains(name.id.as_str())))
            });
            if returned_by_function {
                // whether it is autouse is what the function's declarations say
                self.name(key, false);
            } else {
                self.name(key, true);
                self.name(FixtureName::Unknown, true);
            }
        }

        /// counts a write to, or deletion from, the namespace under `key`
        fn note_key(&mut self, key: &FixtureName) {
            if let FixtureName::Explicit { name, .. } = key {
                *self.key_writes.entry(name.clone()).or_default() += 1;
            }
        }

        fn visit_nested_body(&mut self, body: &'a [ast::Stmt], in_function: bool) {
            let was_nested = std::mem::replace(&mut self.nested, true);
            let was_in_class_body = std::mem::replace(&mut self.in_class_body, !in_function);
            let in_function = self.in_function || in_function;
            let was_in_function = std::mem::replace(&mut self.in_function, in_function);
            self.visit_body(body);
            self.nested = was_nested;
            self.in_class_body = was_in_class_body;
            self.in_function = was_in_function;
        }
    }

    impl<'a> Visitor<'a> for Unbound<'_, 'a> {
        fn visit_interpolated_string_element(
            &mut self,
            element: &'a ast::InterpolatedStringElement,
        ) {
            if let ast::InterpolatedStringElement::Interpolation(interpolation) = element {
                self.visit_read(&interpolation.expression);
                if let Some(format) = &interpolation.format_spec {
                    for element in &format.elements {
                        self.visit_interpolated_string_element(element);
                    }
                }
            }
        }

        fn visit_stmt(&mut self, statement: &'a ast::Stmt) {
            match statement {
                ast::Stmt::FunctionDef(function) => {
                    if self.in_function && !function.decorator_list.is_empty() {
                        self.declares(self.index.try_definition(self.db, function));
                    }
                    for decorator in &function.decorator_list {
                        self.visit_decorator(decorator);
                    }
                    self.visit_parameters(&function.parameters);
                    let runs_after_collection =
                        self.runs_after_collection || self.runs_after_collection(function);
                    let ran_after_collection =
                        std::mem::replace(&mut self.runs_after_collection, runs_after_collection);
                    self.visit_nested_body(&function.body, true);
                    self.runs_after_collection = ran_after_collection;
                }
                ast::Stmt::ClassDef(class) => {
                    for decorator in &class.decorator_list {
                        self.visit_decorator(decorator);
                    }
                    if let Some(arguments) = &class.arguments {
                        self.visit_arguments(arguments);
                    }
                    self.visit_nested_body(&class.body, false);
                }
                ast::Stmt::Assign(ast::StmtAssign {
                    targets,
                    value,
                    range,
                    ..
                }) => {
                    self.in_top_level_statement = !self.nested && self.top_level.contains(range);
                    for target in targets {
                        if self.in_function
                            && let ast::Expr::Name(target) = target
                        {
                            self.declares(self.index.try_definition(self.db, target));
                        }
                    }
                    for target in targets {
                        match target {
                            ast::Expr::Subscript(subscript)
                                if self.is_namespace(&subscript.value) =>
                            {
                                self.writes(key_name(&subscript.slice), Some(value));
                                self.visit_expr(&subscript.slice);
                            }
                            ast::Expr::Attribute(attribute)
                                if self.may_be_module_or_class(&attribute.value) =>
                            {
                                self.writes(
                                    FixtureName::Explicit {
                                        name: attribute.attr.id.clone(),
                                        range: None,
                                    },
                                    Some(value),
                                );
                            }
                            target => self.visit_expr(target),
                        }
                    }
                    self.visit_assigned(targets, value);
                }
                ast::Stmt::AnnAssign(assignment) => {
                    for decorator in &assignment.decorator_list {
                        self.visit_decorator(decorator);
                    }
                    self.visit_expr(&assignment.annotation);
                    self.visit_expr(&assignment.target);
                    if let Some(value) = &assignment.value {
                        self.visit_assigned(std::slice::from_ref(&*assignment.target), value);
                    }
                }
                ast::Stmt::Expr(statement) => self.visit_read(&statement.value),
                ast::Stmt::If(statement) => {
                    self.visit_test(statement.pattern.as_deref(), &statement.test);
                    self.visit_body(&statement.body);
                    for clause in &statement.elif_else_clauses {
                        if let Some(test) = &clause.test {
                            self.visit_test(clause.pattern.as_deref(), test);
                        }
                        self.visit_body(&clause.body);
                    }
                }
                ast::Stmt::While(statement) => {
                    self.visit_read(&statement.test);
                    self.visit_body(&statement.body);
                    self.visit_body(&statement.orelse);
                }
                ast::Stmt::Assert(statement) => {
                    self.visit_read(&statement.test);
                    if let Some(message) = &statement.msg {
                        self.visit_read(message);
                    }
                }
                statement => visitor::walk_stmt(self, statement),
            }
        }

        fn visit_expr(&mut self, expression: &'a ast::Expr) {
            // a use that only reads the module's own object is visited by `visit_read`, so this one
            // passes it on
            if self.own_module.is(expression) {
                if !self.runs_after_collection {
                    self.writes_anything();
                }
                self.visit_read(expression);
                return;
            }
            match expression {
                ast::Expr::Lambda(lambda) => {
                    if let Some(parameters) = &lambda.parameters {
                        self.visit_parameters(parameters);
                    }
                    let was_nested = std::mem::replace(&mut self.nested, true);
                    let was_in_function = std::mem::replace(&mut self.in_function, true);
                    self.visit_expr(&lambda.body);
                    self.nested = was_nested;
                    self.in_function = was_in_function;
                }
                // reading a name of the namespace writes nothing
                ast::Expr::Subscript(subscript)
                    if subscript.ctx.is_load() && self.is_namespace(&subscript.value) =>
                {
                    self.visit_expr(&subscript.slice);
                }
                ast::Expr::Subscript(subscript)
                    if subscript.ctx.is_store() && self.is_namespace(&subscript.value) =>
                {
                    self.writes(key_name(&subscript.slice), None);
                    self.visit_expr(&subscript.slice);
                }
                ast::Expr::Subscript(subscript)
                    if subscript.ctx.is_del() && self.is_namespace(&subscript.value) =>
                {
                    self.note_key(&key_name(&subscript.slice));
                    self.visit_expr(&subscript.slice);
                }
                ast::Expr::Attribute(attribute)
                    if attribute.ctx.is_store()
                        && self.may_be_module_or_class(&attribute.value) =>
                {
                    self.writes(
                        FixtureName::Explicit {
                            name: attribute.attr.id.clone(),
                            range: None,
                        },
                        None,
                    );
                }
                ast::Expr::Attribute(attribute)
                    if attribute.ctx.is_del() && self.own_module.may_be(&attribute.value) =>
                {
                    self.note_key(&FixtureName::Explicit {
                        name: attribute.attr.id.clone(),
                        range: None,
                    });
                }
                ast::Expr::Attribute(attribute)
                    if matches!(attribute.attr.as_str(), "__dict__" | "__setattr__")
                        && self.may_be_module_or_class(&attribute.value) =>
                {
                    self.writes_anything();
                }
                ast::Expr::Attribute(attribute) => self.visit_read(&attribute.value),
                // a t-string holds the values it is written with, where an f-string is only text
                ast::Expr::TString(t_string) => {
                    for interpolation in t_string
                        .value
                        .elements()
                        .filter_map(|element| element.as_interpolation())
                    {
                        self.visit_expr(&interpolation.expression);
                    }
                }
                ast::Expr::UnaryOp(operation) => self.visit_read(&operation.operand),
                ast::Expr::If(conditional) => {
                    self.visit_read(&conditional.test);
                    self.visit_expr(&conditional.body);
                    self.visit_expr(&conditional.orelse);
                }
                ast::Expr::Compare(compare) => {
                    for operand in &compare.operands {
                        self.visit_read(operand);
                    }
                }
                ast::Expr::Call(call) => {
                    match call.func.as_ref() {
                        // reading the namespace writes nothing
                        ast::Expr::Attribute(method)
                            if self.is_namespace(&method.value)
                                && matches!(
                                    method.attr.as_str(),
                                    "get"
                                        | "keys"
                                        | "values"
                                        | "items"
                                        | "copy"
                                        | "__contains__"
                                        | "__getitem__"
                                ) =>
                        {
                            self.visit_arguments(&call.arguments);
                            return;
                        }
                        callee if self.is_builtin(callee, "setattr") => {
                            let [target, key, value, ..] = &*call.arguments.args else {
                                self.visit_arguments(&call.arguments);
                                return;
                            };
                            if self.may_be_module_or_class(target) {
                                self.writes(key_name(key), Some(value));
                            }
                            self.visit_read(target);
                            self.visit_expr(key);
                            self.visit_expr(value);
                            return;
                        }
                        callee
                            if call
                                .arguments
                                .iter_source_order()
                                .any(|argument| self.own_module.is(argument.value()))
                                && self.only_reads(callee) =>
                        {
                            if self.is_builtin(callee, "delattr")
                                && let [_, key] = &*call.arguments.args
                            {
                                self.note_key(&key_name(key));
                            }
                            self.visit_expr(callee);
                            // `getattr` gives its default back
                            let gives_back = self.is_builtin(callee, "getattr");
                            for (position, argument) in call.arguments.args.iter().enumerate() {
                                if gives_back && position == 2 {
                                    self.visit_expr(argument);
                                } else {
                                    self.visit_read(argument);
                                }
                            }
                            for keyword in &call.arguments.keywords {
                                self.visit_read(&keyword.value);
                            }
                            return;
                        }
                        callee
                            if self.is_builtin(callee, "exec")
                                || self.is_builtin(callee, "eval") =>
                        {
                            // code run without a namespace of its own runs in the caller's
                            let namespace = call.arguments.args.get(1).or_else(|| {
                                call.arguments
                                    .find_keyword("globals")
                                    .map(|keyword| &keyword.value)
                            });
                            if namespace.is_none_or(|namespace| self.is_namespace(namespace)) {
                                self.writes_anything();
                            }
                            self.visit_arguments(&call.arguments);
                            return;
                        }
                        callee
                            if self.is_builtin(callee, "vars")
                                && call
                                    .arguments
                                    .args
                                    .first()
                                    .is_some_and(|target| self.may_be_module_or_class(target)) =>
                        {
                            self.writes_anything();
                        }
                        _ => {}
                    }
                    // the namespace itself, called for, may be written through
                    if self.is_namespace(expression) {
                        self.writes_anything();
                        return;
                    }
                    visitor::walk_expr(self, expression);
                }
                expression => visitor::walk_expr(self, expression),
            }
        }
    }

    let _home = super::project::HomeComputation::enter("pytest::fixtures::unbound_fixtures");
    let table = place_table(db, global_scope(db, file));
    let binds = |name: &str| {
        table
            .symbol_id(name)
            .is_some_and(|symbol| table.symbol(symbol).is_bound())
    };
    if binds("__getattr__") && binds("__dir__") {
        return UnboundFixtures {
            unread: UnreadFixtures {
                any_name: true,
                may_be_autouse: true,
                ..UnreadFixtures::default()
            },
            written: Box::default(),
            rebinds_any: true,
            rebound_patterns: Box::default(),
        };
    }

    let module = parsed_module(db, file.python_file(db)).load(db);
    let mut classes = FxHashSet::default();
    let mut functions = FxHashSet::default();
    let mut statements: Vec<&ast::Stmt> = module.suite().iter().collect();
    // the statements of the module's own scope, through its compound statements
    while let Some(statement) = statements.pop() {
        match statement {
            ast::Stmt::ClassDef(class) => {
                classes.insert(class.name.id.as_str());
            }
            ast::Stmt::FunctionDef(function) => {
                functions.insert(function.name.id.as_str());
            }
            ast::Stmt::If(node) => {
                statements.extend(&node.body);
                for clause in &node.elif_else_clauses {
                    statements.extend(&clause.body);
                }
            }
            ast::Stmt::Try(node) => {
                statements.extend(&node.body);
                statements.extend(&node.orelse);
                statements.extend(&node.finalbody);
                for handler in &node.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    statements.extend(&handler.body);
                }
            }
            ast::Stmt::With(node) => statements.extend(&node.body),
            ast::Stmt::For(node) => {
                statements.extend(&node.body);
                statements.extend(&node.orelse);
            }
            ast::Stmt::While(node) => {
                statements.extend(&node.body);
                statements.extend(&node.orelse);
            }
            _ => {}
        }
    }
    let mut unbound = Unbound {
        db,
        file,
        index: semantic_index(db, file),
        scope: global_scope(db, file),
        in_function: false,
        nested: false,
        in_class_body: false,
        runs_after_collection: false,
        own_module: OwnModule::new(db, file, module.suite()),
        classes,
        functions,
        found: UnreadFixtures::default(),
        written: Vec::new(),
        rebinds_any: false,
        rebound_patterns: Vec::new(),
        top_level: module.suite().iter().map(Ranged::range).collect(),
        in_top_level_statement: false,
        key_writes: FxHashMap::default(),
    };
    unbound.visit_body(module.suite());
    // a write is read as the binding of its name only where nothing else may bind it: no statement
    // of the module, and no other write or deletion through the namespace
    let mut written: Vec<(Name, Definition<'db>)> = unbound
        .written
        .into_iter()
        .filter(|(name, _)| {
            !binds(name) && unbound.key_writes.get(name).copied().unwrap_or_default() == 1
        })
        .collect();
    written.dedup();
    let mut unread = unbound.found;
    if !written.is_empty() {
        let names: Vec<Name> = unread
            .names
            .iter()
            .filter(|name| !written.iter().any(|(written, _)| written == *name))
            .cloned()
            .collect();
        unread.names = names.into_boxed_slice();
    }
    UnboundFixtures {
        unread,
        written: written.into_boxed_slice(),
        rebinds_any: unbound.rebinds_any,
        rebound_patterns: unbound.rebound_patterns.into_boxed_slice(),
    }
}

/// what [`unbound_fixtures`] finds a module may hold
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct UnboundFixtures<'db> {
    /// the fixtures it may hold that are not read
    unread: UnreadFixtures,
    /// the fixtures its own scope writes to its namespace under a literal name, each with the
    /// declaration of the fixture written, which no `name` of its decorator renames:
    /// `globals()["written"] = declared`
    written: Box<[(Name, Definition<'db>)]>,
    /// whether a write through its namespace may rebind any of its attributes, a fixture it
    /// declares among them, as `globals().update(...)` or `globals()[key] = ...` may
    rebinds_any: bool,
    /// the patterns of the names of the attributes a write through its namespace may rebind, as
    /// `globals()[f"_{scope}_runner"] = ...` may
    rebound_patterns: Box<[NamePattern]>,
}

impl UnboundFixtures<'_> {
    /// whether a write through the namespace may rebind the attribute `name`
    fn may_rebind(&self, name: &Name) -> bool {
        self.rebinds_any
            || self
                .rebound_patterns
                .iter()
                .any(|pattern| pattern.matches(name))
    }
}

/// the name of the attribute `key` spells: a literal, an f-string, or anything else
fn key_name(key: &ast::Expr) -> FixtureName {
    match key {
        ast::Expr::StringLiteral(literal) => FixtureName::Explicit {
            name: Name::new(literal.value.to_str()),
            range: None,
        },
        ast::Expr::FString(f_string) => f_string_fixture_name(f_string),
        _ => FixtureName::Unknown,
    }
}

/// the builtins that neither change an object they are given nor give it back, other than the default
/// of `getattr`
const READING_BUILTINS: [&str; 15] = [
    "ascii",
    "bool",
    "callable",
    "delattr",
    "dir",
    "format",
    "getattr",
    "hasattr",
    "hash",
    "id",
    "isinstance",
    "print",
    "repr",
    "str",
    "type",
];

/// the expressions of a module that may give the module's own object:
///
/// ```py
/// sys.modules[__name__]
/// sys.modules.get(__name__)
///
/// import test_api  # in `test_api.py`
/// this = test_api
/// ```
///
/// only names are followed: what a function returns, a container holds or an attribute other than
/// the module's own name is bound to is not. code that puts the object there passes it on
///
/// `sys.modules[name]` may be the module's own object too, and a write to it is read as one to the
/// module (see [`Self::may_be`]). but code that passes on whichever module it is given the name of,
/// as `pytest.importorskip` returns one, says nothing about its own (see [`Self::is`])
struct OwnModule<'db, 'a> {
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: Option<ModuleName>,
    /// whether the module spells `modules`, without which it reads no `sys.modules`
    spells_modules: bool,
    /// the names some scope of the module binds to its own object
    names: FxHashSet<&'a str>,
    /// the names the module's own scope binds to some `sys.modules[...]`
    module_names: FxHashSet<&'a str>,
    /// the names and attributes the module reads
    used: FxHashSet<&'a str>,
    /// whether each of `names`, read in a function where only the module's own scope binds it, gives
    /// the module's own object
    global_reads: RefCell<FxHashMap<&'a str, bool>>,
    /// the definitions known to bind the module's own object
    definitions: RefCell<FxHashSet<Definition<'db>>>,
}

impl<'db, 'a> OwnModule<'db, 'a> {
    fn new(db: &'db dyn Db, file: ProgramFile<'db>, suite: &'a [ast::Stmt]) -> Self {
        /// the names a module spells and assigns
        #[derive(Default)]
        struct Names<'a> {
            spells_modules: bool,
            /// the names assigned to, each with the value it is assigned
            assigned: Vec<(&'a str, &'a ast::Expr)>,
            /// those assigned to in the module's own scope
            assigned_globally: Vec<(&'a str, &'a ast::Expr)>,
            used: FxHashSet<&'a str>,
            nested: bool,
            /// the names imports bind, each with the statement, `None` for `import`, and the name
            /// imported
            imported: Vec<(&'a str, Option<&'a ast::StmtImportFrom>, &'a str)>,
        }

        impl<'a> Names<'a> {
            fn assigns(&mut self, target: &'a ast::ExprName, value: &'a ast::Expr) {
                self.assigned.push((target.id.as_str(), value));
                if !self.nested {
                    self.assigned_globally.push((target.id.as_str(), value));
                }
            }
        }

        impl<'a> Visitor<'a> for Names<'a> {
            fn visit_stmt(&mut self, statement: &'a ast::Stmt) {
                match statement {
                    ast::Stmt::FunctionDef(_) | ast::Stmt::ClassDef(_) => {
                        let was_nested = std::mem::replace(&mut self.nested, true);
                        visitor::walk_stmt(self, statement);
                        self.nested = was_nested;
                        return;
                    }
                    ast::Stmt::Assign(assignment) => {
                        for target in &assignment.targets {
                            if let ast::Expr::Name(target) = target {
                                self.assigns(target, &assignment.value);
                            }
                        }
                    }
                    ast::Stmt::AnnAssign(assignment) => {
                        if let ast::Expr::Name(target) = &*assignment.target
                            && let Some(value) = &assignment.value
                        {
                            self.assigns(target, value);
                        }
                    }
                    ast::Stmt::Import(ast::StmtImport { names, .. })
                    | ast::Stmt::ImportFrom(ast::StmtImportFrom { names, .. }) => {
                        for alias in names {
                            let imported = alias.name.as_str();
                            let bound = alias.asname.as_ref().unwrap_or(&alias.name).as_str();
                            self.spells_modules |= imported == "modules";
                            self.imported
                                .push((bound, statement.as_import_from_stmt(), imported));
                        }
                    }
                    _ => {}
                }
                visitor::walk_stmt(self, statement);
            }

            fn visit_expr(&mut self, expression: &'a ast::Expr) {
                match expression {
                    ast::Expr::Attribute(attribute) => {
                        self.spells_modules |= attribute.attr.as_str() == "modules";
                        self.used.insert(attribute.attr.as_str());
                    }
                    ast::Expr::Name(name) if name.ctx.is_load() => {
                        self.used.insert(name.id.as_str());
                    }
                    ast::Expr::Named(named) => {
                        if let ast::Expr::Name(target) = &*named.target {
                            self.assigns(target, &named.value);
                        }
                    }
                    _ => {}
                }
                walk_expr(self, expression);
            }
        }

        let mut found = Names::default();
        found.visit_body(suite);

        let name = file_to_module(db, file.resolver_file(db)).map(|module| module.name(db).clone());
        let importing_file = ImportingFile::File(file.file(db), file.resolver_environment(db));
        let imports_itself = |from: Option<&ast::StmtImportFrom>, imported: &str| {
            // the name of the module ends every name it is imported by
            if name.as_ref().map(ModuleName::last_component) != imported.rsplit('.').next() {
                return false;
            }
            let Some(imported) = ModuleName::new(imported) else {
                return false;
            };
            let imported = match from {
                None => imported,
                Some(from) => {
                    let Ok(package) = ModuleName::from_import_statement(db, importing_file, from)
                    else {
                        return false;
                    };
                    package.join(&imported)
                }
            };
            resolve_module(db, importing_file, &imported)
                .and_then(|module| module.file(db))
                .is_some_and(|resolved| resolved == file.file(db))
        };
        let imported: FxHashSet<&'a str> = found
            .imported
            .into_iter()
            .filter(|(_, from, imported)| imports_itself(*from, imported))
            .map(|(bound, _, _)| bound)
            .collect();
        let mut own = Self {
            db,
            file,
            name,
            spells_modules: found.spells_modules,
            names: imported,
            module_names: FxHashSet::default(),
            used: found.used,
            global_reads: RefCell::default(),
            definitions: RefCell::default(),
        };
        own.module_names = found
            .assigned_globally
            .into_iter()
            .filter(|(_, value)| own.is_any_module(value))
            .map(|(target, _)| target)
            .collect();
        // the names assigned the module's object, then those assigned one of them
        let mut aliases: FxHashMap<&str, Vec<&'a str>> = FxHashMap::default();
        let mut pending: Vec<&'a str> = own.names.iter().copied().collect();
        for (target, value) in found.assigned {
            match value {
                ast::Expr::Name(source) => {
                    aliases.entry(source.id.as_str()).or_default().push(target);
                }
                value if own.is(value) => pending.push(target),
                _ => {}
            }
        }
        while let Some(name) = pending.pop() {
            own.names.insert(name);
            pending.extend(aliases.remove(name).unwrap_or_default());
        }
        own.global_reads.take();
        own
    }

    /// returns whether `expression` may be the module's own object: [`Self::is`], or whichever
    /// module `sys.modules` holds under some name, or a name the module's own scope binds to one
    fn may_be(&self, expression: &ast::Expr) -> bool {
        self.is_any_module(expression)
            || matches!(expression, ast::Expr::Name(name)
                if self.module_names.contains(name.id.as_str()))
            || self.is(expression)
    }

    /// returns whether `expression` is the module's own object, as far as the names it is spelled
    /// with say
    fn is(&self, expression: &ast::Expr) -> bool {
        self.is_through(expression, &mut FxHashSet::default())
    }

    fn is_through(&self, expression: &ast::Expr, visited: &mut FxHashSet<Definition<'db>>) -> bool {
        match expression {
            ast::Expr::Name(name) => {
                name.ctx.is_load()
                    && self
                        .names
                        .get(name.id.as_str())
                        .is_some_and(|spelled| self.is_read_by(name, spelled, visited))
            }
            ast::Expr::Named(named) => self.is_through(&named.value, visited),
            ast::Expr::Attribute(attribute) => {
                attribute.ctx.is_load()
                    && self.name.as_ref().map(ModuleName::last_component)
                        == Some(attribute.attr.as_str())
                    && super::nodes::resolved_values(
                        self.db,
                        global_scope(self.db, self.file),
                        expression,
                        &mut FxHashSet::default(),
                    )
                    .iter()
                    .any(|value| self.is_resolved_by(value))
            }
            _ => self
                .module_key(expression)
                .is_some_and(|key| self.is_own_key(key)),
        }
    }

    /// returns whether `expression` is a module `sys.modules` holds, under whichever name
    fn is_any_module(&self, expression: &ast::Expr) -> bool {
        self.module_key(expression).is_some()
    }

    /// the name `expression` looks up in `sys.modules`, by a subscript or by `get`
    fn module_key<'e>(&self, expression: &'e ast::Expr) -> Option<&'e ast::Expr> {
        let (modules, key) = match expression {
            ast::Expr::Subscript(subscript) => (&*subscript.value, &*subscript.slice),
            ast::Expr::Call(call) => match &*call.func {
                ast::Expr::Attribute(method) if method.attr.as_str() == "get" => {
                    (&*method.value, call.arguments.args.first()?)
                }
                _ => return None,
            },
            _ => return None,
        };
        self.is_modules(modules).then_some(key)
    }

    /// what the functions around the scope `name` is read in bind it to, where one of them does and
    /// that scope does not
    fn enclosing_bindings(&self, name: &ast::ExprName) -> Option<Vec<Definition<'db>>> {
        let index = semantic_index(self.db, self.file);
        let start = index.try_expression_scope_id(&ast::ExprRef::Name(name))?;
        for (scope_id, scope) in index.visible_ancestor_scopes(start) {
            if scope_id.is_global() {
                return None;
            }
            let scope_id_in_file = scope_id.to_scope_id(self.db, self.file);
            let table = place_table(self.db, scope_id_in_file);
            let Some(symbol) = table.symbol_id(name.id.as_str()) else {
                continue;
            };
            let declared = table.symbol(symbol);
            if declared.is_global() {
                return None;
            }
            if declared.is_nonlocal() || !declared.is_bound() {
                continue;
            }
            if scope_id == start {
                return None;
            }
            if scope.kind().is_function_like() {
                return Some(
                    use_def_map(self.db, scope_id_in_file)
                        .reachable_symbol_bindings(symbol)
                        .filter_map(|binding| binding.binding.definition())
                        .collect(),
                );
            }
        }
        None
    }

    /// returns whether the scope `name` is read in binds it, as a function that declares it `global`
    /// may too
    fn is_bound_where_read(&self, name: &ast::ExprName) -> bool {
        semantic_index(self.db, self.file)
            .try_expression_scope_id(&ast::ExprRef::Name(name))
            .is_none_or(|scope| {
                place_table(self.db, scope.to_scope_id(self.db, self.file))
                    .symbol_by_name(name.id.as_str())
                    .is_some_and(Symbol::is_bound)
            })
    }

    /// returns whether `name`, spelled as one of `names`, gives the module's own object
    fn is_read_by(
        &self,
        name: &ast::ExprName,
        spelled: &'a str,
        visited: &mut FxHashSet<Definition<'db>>,
    ) -> bool {
        let is_outermost = visited.is_empty();
        let mut binds_any = |definitions: Vec<Definition<'db>>| {
            // a binding that is not resolved may be any
            definitions.is_empty()
                || definitions
                    .into_iter()
                    .any(|definition| self.is_bound_by(definition, visited))
        };
        if let Some(definitions) = self.enclosing_bindings(name) {
            return binds_any(definitions);
        }
        let is_cached = is_outermost && !self.is_bound_where_read(name);
        if is_cached && let Some(known) = self.global_reads.borrow().get(spelled) {
            return *known;
        }
        let gives_module = binds_any(super::marks::statically_reaching_definitions(
            self.db,
            global_scope(self.db, self.file),
            name,
        ));
        if is_cached {
            self.global_reads.borrow_mut().insert(spelled, gives_module);
        }
        gives_module
    }

    fn is_bound_by(
        &self,
        definition: Definition<'db>,
        visited: &mut FxHashSet<Definition<'db>>,
    ) -> bool {
        if self.definitions.borrow().contains(&definition) {
            return true;
        }
        if !visited.insert(definition) {
            return false;
        }
        let module = parsed_module(self.db, definition.python_file(self.db)).load(self.db);
        let binds_module = match definition.kind(self.db) {
            DefinitionKind::Assignment(assignment) => {
                assignment.unpack().is_none() && self.is_through(assignment.value(&module), visited)
            }
            DefinitionKind::AnnotatedAssignment(assignment) => assignment
                .value(&module)
                .is_some_and(|value| self.is_through(value, visited)),
            DefinitionKind::NamedExpression(named) => {
                self.is_through(&named.node(&module).value, visited)
            }
            DefinitionKind::Import(_) | DefinitionKind::ImportFrom(_) => {
                super::nodes::definition_values(self.db, definition, &mut FxHashSet::default())
                    .iter()
                    .any(|value| self.is_resolved_by(value))
            }
            // a function writes the name with `global`: one of its writes is what put the name
            // among `names`
            DefinitionKind::NestedBindings(_) => true,
            // a loop brings around what its body binds
            DefinitionKind::LoopHeader(_) => {
                let scope = definition.scope(self.db);
                definition.place(self.db).as_symbol().is_some_and(|symbol| {
                    use_def_map(self.db, scope)
                        .reachable_symbol_bindings(symbol)
                        .filter_map(|binding| binding.binding.definition())
                        .any(|definition| self.is_bound_by(definition, visited))
                })
            }
            _ => false,
        };
        if binds_module {
            self.definitions.borrow_mut().insert(definition);
        }
        binds_module
    }

    /// returns whether `value` is the module
    fn is_resolved_by(&self, value: &super::nodes::Resolved<'db>) -> bool {
        let super::nodes::Resolved::Module(name, importing) = value else {
            return false;
        };
        let importing = ImportingFile::File(
            importing.file(self.db),
            importing.resolver_environment(self.db),
        );
        resolve_module(self.db, importing, name)
            .and_then(|module| module.file(self.db))
            .is_some_and(|file| file == self.file.file(self.db))
    }

    /// returns whether `expression` may be `sys.modules`, or `modules` after
    /// `from sys import modules`, as the names it is spelled with resolve (see
    /// [`super::nodes::may_be_module_global`])
    fn is_modules(&self, expression: &ast::Expr) -> bool {
        self.spells_modules
            && super::nodes::may_be_module_global(
                self.db,
                self.file,
                expression,
                KnownModule::Sys,
                "modules",
            )
    }

    /// returns whether `key` spells the name of the module: `__name__`, or the name itself
    fn is_own_key(&self, key: &ast::Expr) -> bool {
        match key {
            ast::Expr::StringLiteral(key) => self
                .name
                .as_ref()
                .is_some_and(|name| key.value.to_str() == name.as_str()),
            ast::Expr::Name(key) => key.id.as_str() == "__name__",
            _ => false,
        }
    }
}

/// finds the bindings of `scope` that may hold a fixture the model does not read
///
/// pytest takes every attribute holding a fixture object as a fixture, however the object was
/// made. the binding's name is the fixture's name unless the object carries another:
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
/// a module may also hold fixtures no binding of its scope declares, such as one declared in one
/// of its functions: see [`unbound_fixtures`]. a binding the checker does not reach may run where
/// pytest runs: see [`runtime_only_bindings`]. a class body may write to its namespace: see
/// [`class_body_binds_unseen_names`]. a test's own binding is read as any other, by its type: a
/// decorator may make a fixture of it
///
/// this is decided by the kind of definition, inferring only decorators and imports, and then by
/// the binding's type, which pytest 8.4 and later decide by, and which before 8.4 rules out only a
/// module that carries no fixture marker: see [`may_hold_fixture_object`] and
/// [`exposure_may_exist_at_runtime`]
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| UnreadFixtures {
        any_name: true,
        may_be_autouse: true,
        ..UnreadFixtures::default()
    },
    heap_size = ruff_memory_usage::heap_size,
)]
pub(super) fn unread_fixtures<'db>(db: &'db dyn Db, scope: ScopeId<'db>) -> UnreadFixtures {
    let _home = super::project::HomeComputation::enter("pytest::fixtures::unread_fixtures");
    let table = place_table(db, scope);
    let mut any_name = false;
    let mut names = Vec::new();
    let mut patterns = Vec::new();
    let mut may_be_autouse = false;

    for (symbol_id, bindings) in use_def_map(db, scope).all_end_of_scope_symbol_bindings() {
        let name = table.symbol(symbol_id).name();
        let resolution = end_of_scope_resolution(db, scope, bindings);
        for definition in resolution.definitions().iter().copied() {
            match unread_definition(db, definition, name) {
                UnreadDefinition::Read | UnreadDefinition::Unread(UnreadBinding::NotAFixture) => {}
                UnreadDefinition::Unnamed { autouse } => {
                    any_name = true;
                    may_be_autouse |= autouse;
                }
                UnreadDefinition::Pattern { pattern, autouse } => {
                    if !patterns.contains(pattern) {
                        patterns.push(pattern.clone());
                    }
                    may_be_autouse |= autouse;
                }
                UnreadDefinition::Unread(UnreadBinding::OwnName) => {
                    tracing::debug!(
                        "`{name}` in `{}` may be a pytest fixture of its name",
                        definition.file(db).path(db)
                    );
                    names.push(name.clone());
                    may_be_autouse = true;
                }
                UnreadDefinition::Unread(UnreadBinding::AnyName) => {
                    may_be_autouse = true;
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

    for (name, binding) in runtime_only_bindings(db, scope) {
        match binding {
            UnreadBinding::NotAFixture => continue,
            UnreadBinding::OwnName => names.push(name.clone()),
            UnreadBinding::AnyName => any_name = true,
        }
        tracing::debug!(
            "`{name}` in `{}` may be a fixture at runtime though the checker does not reach it",
            scope.file(db).path(db)
        );
        may_be_autouse = true;
    }

    let file = scope.program_file(db);
    let module = parsed_module(db, file.python_file(db)).load(db);
    if let NodeWithScopeKind::Class(class) = scope.node(db)
        && class_body_binds_unseen_names(db, file, &class.node(&module).body)
    {
        tracing::debug!(
            "a class body of `{}` may bind names it does not show",
            scope.file(db).path(db)
        );
        any_name = true;
        may_be_autouse = true;
    }

    if scope.node(db).scope_kind().is_module() {
        let declared = &unbound_fixtures(db, scope.program_file(db)).unread;
        any_name |= declared.any_name;
        may_be_autouse |= declared.may_be_autouse;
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
        may_be_autouse,
    }
}

/// what one end-of-scope binding of `name` contributes to [`UnreadFixtures`]
enum UnreadDefinition<'db> {
    /// nothing: pytest never sees it, or it is recognised as a declaration or an alias of one
    Read,
    /// a declaration whose fixture's name is not known, and whether it may be autouse
    Unnamed { autouse: bool },
    /// a declaration whose fixture's name is only known to match a pattern, and whether it may be
    /// autouse
    Pattern {
        pattern: &'db NamePattern,
        autouse: bool,
    },
    /// a binding not recognised as a declaration, and what it may expose
    Unread(UnreadBinding),
}

/// what the end-of-scope binding `definition` of `name` contributes to [`UnreadFixtures`]
fn unread_definition<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    name: &Name,
) -> UnreadDefinition<'db> {
    // pytest never sees what only a type checker runs
    if is_type_checking_only(db, definition) {
        return UnreadDefinition::Read;
    }
    if let Some(declaration) = fixture_declaration(db, definition) {
        let autouse = declaration.autouse != Autouse::No;
        match &declaration.name {
            FixtureName::Unknown => return UnreadDefinition::Unnamed { autouse },
            FixtureName::Pattern(pattern) => return UnreadDefinition::Pattern { pattern, autouse },
            FixtureName::Default | FixtureName::Explicit { .. } => {}
        }
    }
    let source = alias_reading(db, definition);
    if !exposures_contributed_by_definition(db, definition, name).is_empty() {
        return match source {
            AliasReading::Read | AliasReading::Nested => UnreadDefinition::Read,
            AliasReading::Unread | AliasReading::Rebound => {
                UnreadDefinition::Unread(UnreadBinding::OwnName)
            }
        };
    }
    UnreadDefinition::Unread(match (unread_binding(db, definition), source) {
        // the bindings the alias's type is read from hold no fixture, but others may have run
        (UnreadBinding::NotAFixture, AliasReading::Rebound) => UnreadBinding::OwnName,
        (_, AliasReading::Nested) => UnreadBinding::NotAFixture,
        (binding, _) => binding,
    })
}

/// the bindings of `scope` that may run although the checker never reaches them, with what each
/// may expose
///
/// the checker takes `TYPE_CHECKING` to be true and the python version and platform to be the ones
/// configured, and none of those holds for certain at runtime, where pytest runs:
///
/// ```py
/// if TYPE_CHECKING:
///     def resource() -> int: ...  # what the checker reads, which pytest never sees
/// else:
///     @pytest.fixture
///     def resource(): ...  # what pytest finds
///
/// if sys.version_info >= (3, 14):
///     @pytest.fixture
///     def new_resource(): ...  # found when the tests run on python 3.14
/// ```
///
/// what such a binding holds is never inferred, since the checker infers nothing it does not
/// reach: a declaration exposes the name its decorator gives, and any other binding what its kind
/// of definition allows (see [`unread_binding_by_kind`])
fn runtime_only_bindings<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
) -> impl Iterator<Item = (Name, UnreadBinding)> {
    runtime_only_definitions(db, scope)
        .iter()
        .map(move |(name, definition)| runtime_only_binding(db, name, *definition))
}

/// the definitions [`runtime_only_bindings`] reads, each with its symbol's name: reading what one
/// may expose follows its decorators and imports, which a lookup does only for the definitions
/// that may expose the name it looks up
///
/// deciding whether a binding may run reads the conditions it is under, which may meet a lookup
/// in a cycle, and that starts from none
#[salsa::tracked(
    returns(deref),
    cycle_initial = |_, _, _, _| Box::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn runtime_only_definitions<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
) -> Box<[(Name, Definition<'db>)]> {
    let _home =
        super::project::HomeComputation::enter("pytest::fixtures::runtime_only_definitions");
    let file = scope.program_file(db);
    let index = semantic_index(db, file);
    let table = place_table(db, scope);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let file_scope = scope.file_scope_id(db);
    let body = match scope.node(db) {
        NodeWithScopeKind::Module => module.suite(),
        NodeWithScopeKind::Class(class) => &class.node(&module).body,
        _ => return Box::default(),
    };
    use_def_map(db, scope)
        .definitions_with_usage()
        .filter_map(|(_, definition, _)| {
            let symbol = definition.place(db).as_symbol()?;
            let range = definition.full_range(db, &module).range();
            if index.is_in_type_checking_block(file_scope, range)
                || is_range_reachable(db, index, file_scope, range)
                || !may_run_at_runtime(body, range, file.python_version(db), &|expression| {
                    super::nodes::runtime_name(db, scope, expression)
                })
            {
                return None;
            }
            Some((table.symbol(symbol).name().clone(), definition))
        })
        .collect()
}

/// what one of the [`runtime_only_definitions`] may expose, and the name it may expose it as
fn runtime_only_binding<'db>(
    db: &'db dyn Db,
    name: &Name,
    definition: Definition<'db>,
) -> (Name, UnreadBinding) {
    let file = definition.program_file(db);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let binding = match definition.kind(db) {
        DefinitionKind::Function(function) => {
            match runtime_only_declaration(db, file, &function.node(&module).decorator_list) {
                None => UnreadBinding::NotAFixture,
                Some(FixtureName::Default) => UnreadBinding::OwnName,
                Some(FixtureName::Explicit { name, .. }) => return (name, UnreadBinding::OwnName),
                Some(FixtureName::Pattern(_) | FixtureName::Unknown) => UnreadBinding::AnyName,
            }
        }
        _ if is_pytest_own_module(db, file) => UnreadBinding::NotAFixture,
        // a value read off an import of the standard library's holds no fixture
        DefinitionKind::Assignment(assignment)
            if runtime_only_value_holds_no_fixture(db, file, assignment.value(&module)) =>
        {
            UnreadBinding::NotAFixture
        }
        _ => unread_binding_by_kind(db, definition),
    };
    (name.clone(), binding)
}

/// returns whether the statement at `range` among `body`, a module's or a class's statements, may
/// run where pytest runs, by the conditions of the branches it is on, read as they hold at runtime:
/// `TYPE_CHECKING` is false there, and the python version may be any from `minimum` on. a condition
/// that is neither of those nor a literal may hold either way
pub(super) fn may_run_at_runtime(
    body: &[ast::Stmt],
    range: TextRange,
    minimum: PythonVersion,
    names: &RuntimeNames<'_>,
) -> bool {
    let Some(statement) = body
        .iter()
        .find(|statement| statement.range().contains_range(range))
    else {
        return true;
    };
    let nested = |body: &[ast::Stmt]| {
        body.iter()
            .any(|statement| statement.range().contains_range(range))
            .then(|| may_run_at_runtime(body, range, minimum, names))
    };
    match statement {
        ast::Stmt::If(node) => {
            let test = runtime_truthiness(&node.test, minimum, names);
            if let Some(may_run) = nested(&node.body) {
                return test.may_be_true() && may_run;
            }
            // a later clause runs only when every test before it fails
            let mut earlier_may_fail = test.may_be_false();
            for clause in &node.elif_else_clauses {
                let test = clause.test.as_ref().map_or(Truthiness::AlwaysTrue, |test| {
                    runtime_truthiness(test, minimum, names)
                });
                if let Some(may_run) = nested(&clause.body) {
                    return earlier_may_fail && test.may_be_true() && may_run;
                }
                earlier_may_fail &= test.may_be_false();
            }
            true
        }
        ast::Stmt::Try(node) => nested(&node.body)
            .or_else(|| nested(&node.orelse))
            .or_else(|| nested(&node.finalbody))
            .or_else(|| {
                node.handlers.iter().find_map(|handler| {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    nested(&handler.body)
                })
            })
            .unwrap_or(true),
        ast::Stmt::With(node) => nested(&node.body).unwrap_or(true),
        ast::Stmt::For(node) => nested(&node.body)
            .or_else(|| nested(&node.orelse))
            .unwrap_or(true),
        ast::Stmt::While(node) => nested(&node.body)
            .or_else(|| nested(&node.orelse))
            .unwrap_or(true),
        _ => true,
    }
}

/// whether `condition` holds where pytest runs: see [`may_run_at_runtime`]
pub(super) fn runtime_truthiness(
    condition: &ast::Expr,
    minimum: PythonVersion,
    names: &RuntimeNames<'_>,
) -> Truthiness {
    match condition {
        ast::Expr::Name(_) | ast::Expr::Attribute(_)
            if names(condition) == Some(super::nodes::RuntimeName::TypeChecking) =>
        {
            Truthiness::AlwaysFalse
        }
        ast::Expr::UnaryOp(ast::ExprUnaryOp {
            op: ast::UnaryOp::Not,
            operand,
            ..
        }) => runtime_truthiness(operand, minimum, names).negate(),
        ast::Expr::BoolOp(bool_op) => {
            let values = bool_op
                .values
                .iter()
                .map(|value| runtime_truthiness(value, minimum, names));
            match bool_op.op {
                ast::BoolOp::And => {
                    values.fold(Truthiness::AlwaysTrue, |all, value| match (all, value) {
                        (Truthiness::AlwaysFalse, _) | (_, Truthiness::AlwaysFalse) => {
                            Truthiness::AlwaysFalse
                        }
                        (Truthiness::AlwaysTrue, Truthiness::AlwaysTrue) => Truthiness::AlwaysTrue,
                        _ => Truthiness::Ambiguous,
                    })
                }
                ast::BoolOp::Or => {
                    values.fold(Truthiness::AlwaysFalse, |any, value| match (any, value) {
                        (Truthiness::AlwaysTrue, _) | (_, Truthiness::AlwaysTrue) => {
                            Truthiness::AlwaysTrue
                        }
                        (Truthiness::AlwaysFalse, Truthiness::AlwaysFalse) => {
                            Truthiness::AlwaysFalse
                        }
                        _ => Truthiness::Ambiguous,
                    })
                }
            }
        }
        ast::Expr::Compare(compare) => version_comparison(compare, minimum, names),
        condition => literal_condition_truthiness(condition),
    }
}

/// what a name or attribute in a condition resolves to, of the values whose runtime truth is read:
/// `sys.version_info` and `typing.TYPE_CHECKING`
pub(super) type RuntimeNames<'a> = dyn Fn(&ast::Expr) -> Option<super::nodes::RuntimeName> + 'a;

/// whether a comparison of `sys.version_info`, or a prefix of it, with a tuple of integers holds
/// for every python version from `minimum` on, for none, or for some. the version only grows, so it
/// holds for all when it holds for `minimum` and for a version later than any, and for none when it
/// holds for neither
fn version_comparison(
    compare: &ast::ExprCompare,
    minimum: PythonVersion,
    names: &RuntimeNames<'_>,
) -> Truthiness {
    let ([op], [left, right]) = (&*compare.ops, &*compare.operands) else {
        return Truthiness::Ambiguous;
    };
    let (op, length, tuple) = if let Some(length) = version_info_length(left, names) {
        (*op, length, right)
    } else if let Some(length) = version_info_length(right, names) {
        // `(3, 12) <= sys.version_info` is `sys.version_info >= (3, 12)`
        let op = match op {
            ast::CmpOp::Lt => ast::CmpOp::Gt,
            ast::CmpOp::LtE => ast::CmpOp::GtE,
            ast::CmpOp::Gt => ast::CmpOp::Lt,
            ast::CmpOp::GtE => ast::CmpOp::LtE,
            _ => return Truthiness::Ambiguous,
        };
        (op, length, left)
    } else {
        return Truthiness::Ambiguous;
    };
    if !matches!(
        op,
        ast::CmpOp::Lt | ast::CmpOp::LtE | ast::CmpOp::Gt | ast::CmpOp::GtE
    ) {
        return Truthiness::Ambiguous;
    }
    let ast::Expr::Tuple(tuple) = tuple else {
        return Truthiness::Ambiguous;
    };
    let Some(parts) = tuple
        .elts
        .iter()
        .map(|element| match element {
            ast::Expr::NumberLiteral(ast::ExprNumberLiteral {
                value: ast::Number::Int(int),
                ..
            }) => int.as_u64(),
            _ => None,
        })
        .collect::<Option<Vec<u64>>>()
    else {
        return Truthiness::Ambiguous;
    };
    // the configured version gives the major and minor version, and no release: python's tuples
    // compare element by element, and the shorter of two that agree as far as it goes is the lesser
    let known = [u64::from(minimum.major), u64::from(minimum.minor)];
    let mut at_minimum = None;
    for (index, part) in parts.iter().take(length).enumerate() {
        let Some(element) = known.get(index) else {
            return Truthiness::Ambiguous;
        };
        match element.cmp(part) {
            std::cmp::Ordering::Equal => {}
            ordering => {
                at_minimum = Some(ordering);
                break;
            }
        }
    }
    let at_minimum = at_minimum.unwrap_or_else(|| length.cmp(&parts.len()));
    let holds = |ordering: std::cmp::Ordering| match op {
        ast::CmpOp::Lt => ordering.is_lt(),
        ast::CmpOp::LtE => ordering.is_le(),
        ast::CmpOp::Gt => ordering.is_gt(),
        _ => ordering.is_ge(),
    };
    // a version later than any has a greater major version than any tuple gives
    let at_last = if length == 0 || parts.is_empty() {
        length.cmp(&parts.len())
    } else {
        std::cmp::Ordering::Greater
    };
    match (holds(at_minimum), holds(at_last)) {
        (true, true) => Truthiness::AlwaysTrue,
        (false, false) => Truthiness::AlwaysFalse,
        _ => Truthiness::Ambiguous,
    }
}

/// returns the length of the tuple `expression` gives when it spells `sys.version_info`, a tuple of
/// five, or a prefix of it, `sys.version_info[:2]`
fn version_info_length(expression: &ast::Expr, names: &RuntimeNames<'_>) -> Option<usize> {
    let as_index = |expression: Option<&ast::Expr>| match expression {
        Some(ast::Expr::NumberLiteral(ast::ExprNumberLiteral {
            value: ast::Number::Int(int),
            ..
        })) => int.as_u64().and_then(|int| usize::try_from(int).ok()),
        _ => None,
    };
    match expression {
        ast::Expr::Attribute(_) | ast::Expr::Name(_)
            if names(expression) == Some(super::nodes::RuntimeName::VersionInfo) =>
        {
            Some(5)
        }
        ast::Expr::Subscript(subscript) => {
            let ast::Expr::Slice(slice) = subscript.slice.as_ref() else {
                return None;
            };
            if slice.step.is_some()
                || slice
                    .lower
                    .as_deref()
                    .is_some_and(|lower| as_index(Some(lower)) != Some(0))
            {
                return None;
            }
            let length = version_info_length(&subscript.value, names)?;
            Some(match slice.upper.as_deref() {
                None => length,
                upper => as_index(upper)?.min(length),
            })
        }
        _ => None,
    }
}

/// returns whether `value`, assigned where the checker never reaches, is read off an import of a
/// module that holds no fixture, as [`makes_no_fixture`] says: the standard library, pluggy, or
/// pytest's own modules other than the fixture decorator
fn runtime_only_value_holds_no_fixture(
    db: &dyn Db,
    file: ProgramFile<'_>,
    value: &ast::Expr,
) -> bool {
    let (root, attribute) = match value {
        ast::Expr::Name(root) => (root, None),
        ast::Expr::Attribute(attribute) => {
            let mut value = attribute;
            loop {
                match value.value.as_ref() {
                    ast::Expr::Attribute(inner) => value = inner,
                    ast::Expr::Name(root) => break (root, Some(&value.attr.id)),
                    _ => return false,
                }
            }
        }
        _ => return false,
    };
    imported_value(db, file, root, attribute).is_some_and(|value| makes_no_fixture(db, file, value))
}

/// the name a `def` the checker never reaches may declare a fixture under, by its decorators, or
/// `None` when it declares none, as far as the decorators' spelling and the module's imports say:
/// none of the code the checker does not reach is inferred
///
/// a fixture decorator, bare or called with no function, declares one by the name it gives. a
/// decorator imported from the standard library, pluggy or pytest's own modules other than the
/// fixture decorator makes none, and any other may make one of any name
///
/// a new shape this reads must also be read by [`names`], which narrows lookups by it, and a name
/// read other than from a string literal must also be asked for by [`scope_binds_unread_fixture`]
fn runtime_only_declaration(
    db: &dyn Db,
    file: ProgramFile<'_>,
    decorators: &[ast::Decorator],
) -> Option<FixtureName> {
    let mut declared = None;
    for decorator in decorators {
        let (callee, arguments) = match &decorator.expression {
            ast::Expr::Call(call) => (call.func.as_ref(), Some(&call.arguments)),
            expression => (expression, None),
        };
        if imported_fixture_decorator(db, file, callee).is_some()
            && arguments.is_none_or(|arguments| arguments.args.is_empty())
        {
            declared = Some(arguments.map_or(FixtureName::Default, literal_fixture_name));
            continue;
        }
        let root = match callee {
            ast::Expr::Name(root) => Some((root, None)),
            ast::Expr::Attribute(attribute) => match attribute.value.as_ref() {
                ast::Expr::Name(root) => Some((root, Some(&attribute.attr.id))),
                _ => None,
            },
            _ => None,
        };
        let makes_none = root
            .and_then(|(root, attribute)| imported_value(db, file, root, attribute))
            .is_some_and(|callee| makes_no_fixture(db, file, callee));
        if !makes_none {
            return Some(FixtureName::Unknown);
        }
    }
    declared
}

/// whether the class body `scope` may bind names it does not show (see
/// [`class_body_binds_unseen_names`])
#[salsa::tracked(returns(copy), heap_size = ruff_memory_usage::heap_size)]
fn class_rebinds_unseen_names<'db>(db: &'db dyn Db, scope: ScopeId<'db>) -> bool {
    let _home =
        super::project::HomeComputation::enter("pytest::fixtures::class_rebinds_unseen_names");
    let module = parsed_module(db, scope.program_file(db).python_file(db)).load(db);
    match scope.node(db) {
        NodeWithScopeKind::Class(class) => {
            class_body_binds_unseen_names(db, scope.program_file(db), &class.node(&module).body)
        }
        _ => false,
    }
}

/// returns whether a class body of `file` may bind names it does not show, through the builtin
/// `locals`, `vars`, `exec` or `eval` in its own scope, which reach the class's namespace without
/// naming what they bind:
///
/// ```py
/// class TestGroup:
///     locals()["resource"] = pytest.fixture(make)
/// ```
fn class_body_binds_unseen_names<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    body: &[ast::Stmt],
) -> bool {
    struct Writes<'db> {
        db: &'db dyn Db,
        file: ProgramFile<'db>,
        depth: usize,
        found: bool,
    }

    impl<'ast> Visitor<'ast> for Writes<'_> {
        fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
            match statement {
                ast::Stmt::FunctionDef(_) | ast::Stmt::ClassDef(_) => {
                    self.depth += 1;
                    visitor::walk_stmt(self, statement);
                    self.depth -= 1;
                }
                statement => visitor::walk_stmt(self, statement),
            }
        }

        fn visit_expr(&mut self, expression: &'ast ast::Expr) {
            match expression {
                ast::Expr::Name(name)
                    if self.depth == 0
                        && matches!(name.id.as_str(), "locals" | "vars" | "exec" | "eval")
                        && super::marks::may_be_builtin(self.db, self.file, name) =>
                {
                    self.found = true;
                }
                ast::Expr::Lambda(_) => {
                    self.depth += 1;
                    walk_expr(self, expression);
                    self.depth -= 1;
                }
                expression => walk_expr(self, expression),
            }
        }
    }

    let mut writes = Writes {
        db,
        file,
        depth: 0,
        found: false,
    };
    writes.visit_body(body);
    writes.found
}

/// Resolves `name` among a group of plugins registered in an unknown order relative to each other,
/// so that every match is equally viable.
fn fixtures_in_plugin_group<'db>(
    db: &'db dyn Db,
    name: &Name,
    requester: Option<Definition<'db>>,
    group: &[PluginScope<'db>],
) -> FoundFixtures<'db> {
    let mut fixtures = FoundFixtures::default();
    for plugin in group {
        let search_scope = plugin.search_scope(db);
        let overrider = requester.map(Overrider::Nearest);
        for (fixture, exposures) in fixtures_in_search_scope(db, name, overrider, search_scope) {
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
        || !is_available_at_home(db, definition)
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

/// a decorated fixture function
#[derive(Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct FixtureDeclaration<'db> {
    // The definition for the fixture function.
    definition: Definition<'db>,
    // The way in which the fixture exposes a name.
    name: FixtureName,
    // Whether pytest-asyncio's `fixture` declares it, which has pytest-asyncio run it in every
    // mode.
    for_asyncio: bool,
    // Whether pytest asks for it on behalf of every test it serves.
    autouse: Autouse,
    // the scope pytest caches its value for, which bounds the scopes of the fixtures it may ask
    // for
    scope: DeclaredScope,
}

/// whether a fixture's decorator makes it autouse, so that every test the fixture serves asks for
/// it
#[derive(Clone, Copy, Debug, Eq, PartialEq, get_size2::GetSize)]
pub(super) enum Autouse {
    No,
    Yes,
    /// its `autouse` argument is not a literal `bool`, or may be passed through a `**` mapping
    Unknown,
}

impl FixtureDeclaration<'_> {
    /// returns whether the fixture is certainly named `name` when bound as `binding_name`
    pub(super) fn is_named(&self, binding_name: &Name, name: &Name) -> bool {
        match &self.name {
            FixtureName::Default => binding_name == name,
            FixtureName::Explicit { name: explicit, .. } => explicit == name,
            FixtureName::Pattern(_) | FixtureName::Unknown => false,
        }
    }

    /// returns the name the fixture certainly has when bound as `binding_name`, `None` when that
    /// is not known
    pub(super) fn certain_name<'a>(&'a self, binding_name: &'a Name) -> Option<&'a Name> {
        match &self.name {
            FixtureName::Default => Some(binding_name),
            FixtureName::Explicit { name, .. } => Some(name),
            FixtureName::Pattern(_) | FixtureName::Unknown => None,
        }
    }

    /// returns whether pytest-asyncio's `fixture` declares it, which has pytest-asyncio run it in
    /// every mode
    pub(super) fn is_for_asyncio(&self) -> bool {
        self.for_asyncio
    }

    /// returns whether every test the fixture serves asks for it
    pub(super) fn autouse(&self) -> Autouse {
        self.autouse
    }

    /// returns the scope the fixture is declared with, `None` when that is not known exactly
    pub(super) fn scope(&self) -> Option<FixtureScope> {
        match self.scope {
            DeclaredScope::Known(scope) => Some(scope),
            DeclaredScope::Unknown => None,
        }
    }
}

/// a scope pytest caches a fixture's value for, narrowest first (`_pytest.scope.Scope`)
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, get_size2::GetSize)]
pub(in crate::types) enum FixtureScope {
    Function,
    Class,
    Module,
    Package,
    Session,
}

impl FixtureScope {
    /// the scope a `scope` argument spells, as `Scope.from_user` reads it
    fn from_user(scope: &str) -> Option<Self> {
        Some(match scope {
            "function" => Self::Function,
            "class" => Self::Class,
            "module" => Self::Module,
            "package" => Self::Package,
            "session" => Self::Session,
            _ => return None,
        })
    }

    /// the scope as pytest spells it
    pub(in crate::types) fn as_str(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Class => "class",
            Self::Module => "module",
            Self::Package => "package",
            Self::Session => "session",
        }
    }
}

/// the scope a fixture's decorator declares
#[derive(Clone, Copy, Debug, Eq, PartialEq, get_size2::GetSize)]
enum DeclaredScope {
    Known(FixtureScope),
    /// a callable decides it as pytest registers the fixture, or the argument is a value whose
    /// type is not one string literal
    Unknown,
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
pub(super) struct FixtureNameCandidate<'db> {
    name: Name,
    pub(super) exposures: Box<[FixtureExposure<'db>]>,
}

/// How a fixture decorator determines the fixture's public name.
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
enum FixtureName {
    /// Uses the Python binding name at the exposure site.
    Default,
    /// Uses a statically known explicit name.
    Explicit {
        name: Name,
        range: Option<TextRange>,
    },
    /// a public name that ty knows only to match a pattern, such as the one of
    /// `name=f"_{scope}_scoped_runner"`
    Pattern(NamePattern),
    /// Represents a public name that ty cannot determine statically, such as a
    /// dynamically-typed expression or a non-literal `str`.
    Unknown,
}

/// the names an f-string with literal text may evaluate to: its pieces of literal text in order,
/// with any text at all between each two of them
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize)]
pub(super) struct NamePattern {
    /// at least two pieces, one more than the replacement fields that separate them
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

/// classifies a fixture name an f-string spells
///
/// a replacement field may produce any text, even none, so an f-string with no literal text may
/// be empty, which gives the fixture the name of its binding, or anything else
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
            let definition = index.expect_single_definition(db, class_ref);
            is_available_at_home(db, definition)
        }),
        _ => false,
    }
}

/// A class hierarchy or scope searched when resolving a fixture request.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum FixtureSearchScope<'db> {
    /// Searches a class and its statically known ancestors.
    Class(ClassLiteral<'db>),
    /// Searches a single scope.
    Scope(ScopeId<'db>),
}

impl<'db> PluginScope<'db> {
    pub(super) fn search_scope(self, db: &'db dyn Db) -> FixtureSearchScope<'db> {
        match self {
            PluginScope::Module(file) => FixtureSearchScope::Scope(global_scope(db, file)),
            PluginScope::Class(class) => FixtureSearchScope::Class(class),
        }
    }
}

impl<'db> FixtureSearchScope<'db> {
    /// Returns the scopes searched, in order.
    pub(super) fn scopes(self, db: &'db dyn Db) -> impl Iterator<Item = ScopeId<'db>> {
        match self {
            FixtureSearchScope::Class(class) => Either::Left(
                class
                    .iter_mro(db)
                    .filter_map(ClassBase::into_class)
                    .filter(|ancestor| !ancestor.is_object(db))
                    .filter_map(|ancestor| ancestor.static_class_literal_and_specialization(db))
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
///
/// reading a declaration may infer a body that asks, through what the tests of a node use, for the
/// candidates of this very scope. no candidates is the fixpoint's start
#[salsa::tracked(
    returns(deref),
    cycle_initial = |_, _, _, _| Box::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
pub(super) fn fixture_name_candidates<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
) -> Box<[FixtureNameCandidate<'db>]> {
    let _home = super::project::HomeComputation::enter("pytest::fixtures::fixture_name_candidates");
    let is_class_scope = scope.node(db).scope_kind() == ScopeKind::Class;
    let table = place_table(db, scope);
    let mut name_candidates = Vec::new();

    if scope.node(db).scope_kind().is_module() {
        for (name, fixture) in &unbound_fixtures(db, scope.program_file(db)).written {
            name_candidates.push(FixtureNameCandidate {
                name: name.clone(),
                exposures: Box::new([FixtureExposure {
                    name: name.clone(),
                    local_binding: *fixture,
                    fixture: *fixture,
                    source_binding: None,
                }]),
            });
        }
    }

    for (symbol_id, bindings) in use_def_map(db, scope).all_end_of_scope_symbol_bindings() {
        let symbol = table.symbol(symbol_id);
        let name = symbol.name();
        let resolution = end_of_scope_resolution(db, scope, bindings);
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

/// the fixtures `search_scope` exposes, each with the name it exposes it under, once for every
/// attribute of every scope of a class's hierarchy that holds it: pytest registers a fixture for
/// each attribute it finds one in. the shadowed ones are among them, which a lookup of each name
/// decides
pub(super) fn exposed_fixtures<'db>(
    db: &'db dyn Db,
    search_scope: FixtureSearchScope<'db>,
) -> impl Iterator<Item = (&'db Name, Definition<'db>)> {
    search_scope.scopes(db).flat_map(move |scope| {
        fixture_name_candidates(db, scope)
            .iter()
            .flat_map(|candidate| &candidate.exposures)
            .map(|exposure| (&exposure.name, exposure.fixture))
    })
}

/// the names `search_scope` exposes fixtures under (see [`exposed_fixtures`])
pub(super) fn exposed_names<'db>(
    db: &'db dyn Db,
    search_scope: FixtureSearchScope<'db>,
) -> impl Iterator<Item = &'db Name> {
    exposed_fixtures(db, search_scope).map(|(name, _)| name)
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

/// a fixture that asks for its own name, for which pytest gives it the registration of the name
/// before its own, with which of its registrations asks. pytest registers a fixture once for every
/// attribute that holds it, so it may have several: here `wrapped` is registered as `connection`,
/// then again after `db`, which is what it is given
///
/// ```py
/// @pytest.fixture
/// def db() -> int: ...
///
/// @pytest.fixture(name="db")
/// def wrapped(db): ...  # an `int`
///
/// connection = wrapped
/// ```
///
/// its own registrations are never the answer: the one before it may be itself again, which then
/// asks in turn
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Overrider<'db> {
    /// its nearest registration, the last in the scope the lookup starts from
    Nearest(Definition<'db>),
    /// its outermost registration, the first in the scope the lookup starts from
    Outermost(Definition<'db>),
    /// a registration in a scope nearer than the one searched
    Passed(Definition<'db>),
}

impl<'db> Overrider<'db> {
    pub(super) fn fixture(self) -> Definition<'db> {
        match self {
            Self::Nearest(fixture) | Self::Outermost(fixture) | Self::Passed(fixture) => fixture,
        }
    }

    /// the fixture as the scopes past the one the lookup starts from are searched for it
    pub(super) fn passed(self) -> Self {
        Self::Passed(self.fixture())
    }
}

/// Finds the fixtures exposed as `name` in `search_scope`, with the exposures through which each
/// is found. `overrider` is the fixture asking for the one it overrides, which never fulfils its own
/// request.
fn fixtures_in_search_scope<'db>(
    db: &'db dyn Db,
    name: &Name,
    overrider: Option<Overrider<'db>>,
    search_scope: FixtureSearchScope<'db>,
) -> FoundFixtures<'db> {
    select_fixtures(
        &exposures_in_search_scope(db, name, search_scope),
        overrider,
    )
}

/// the exposures of fixtures as `name` in `search_scope`, each with the attribute that holds it. an
/// attribute of an earlier scope of a class's hierarchy shadows the one of its name in a later
fn exposures_in_search_scope<'db>(
    db: &'db dyn Db,
    name: &Name,
    search_scope: FixtureSearchScope<'db>,
) -> Vec<(&'db Name, &'db FixtureExposure<'db>)> {
    match search_scope {
        FixtureSearchScope::Scope(scope) if scope.node(db).scope_kind().is_module() => {
            visible_exposures(
                name,
                std::iter::once(module_fixture_candidates(db, scope, name.clone())),
                |_| true,
            )
        }
        _ => visible_exposures(
            name,
            search_scope
                .scopes(db)
                .map(|scope| fixture_name_candidates(db, scope)),
            |exposure| exposure_may_exist_at_runtime(db, exposure),
        ),
    }
}

/// the exposures as `name` among the candidates of each scope searched, an earlier scope's
/// attribute shadowing a later one's (see [`exposures_in_search_scope`])
fn visible_exposures<'a, 'db: 'a>(
    name: &Name,
    scopes: impl Iterator<Item = &'a [FixtureNameCandidate<'db>]>,
    may_exist_at_runtime: impl Fn(&FixtureExposure<'db>) -> bool,
) -> Vec<(&'a Name, &'a FixtureExposure<'db>)> {
    let mut seen_names = FxHashSet::default();
    let mut visible = Vec::new();
    for candidate in scopes.flatten() {
        // A name supplied by an earlier scope shadows the same name here.
        if !seen_names.insert(&candidate.name) {
            continue;
        }
        visible.extend(
            candidate
                .exposures
                .iter()
                // Request must match public name of the fixture
                .filter(|exposure| *name == exposure.name && may_exist_at_runtime(exposure))
                .map(|exposure| (&candidate.name, exposure)),
        );
    }
    visible
}

/// selects the fixtures a request of a name finds among `exposures`, those of the name in one search
/// scope, each with the attribute that holds it
///
/// pytest registers fixture attributes in sorted `dir()` order and selects the last registration, so
/// this selects the bindings of the lexicographically last attribute. Thus, if `first_fixture` and
/// `second_fixture` both expose `resource`, `second_fixture` wins. a request that `overrider`, one of
/// the scope's fixtures of the name, makes finds the registration before its own (see
/// [`Overrider`]): what `first_fixture` holds where `second_fixture` asks, and nothing where
/// `first_fixture` does. so two fixtures one attribute may hold never find each other:
///
/// ```py
/// if sys.platform == "win32":
///     @pytest.fixture
///     def resource(resource): ...
/// else:
///     @pytest.fixture
///     def resource(resource): ...
/// ```
///
/// - `dir()` ordering: <https://docs.python.org/3/library/functions.html#dir>
/// - Fixture discovery: <https://github.com/pytest-dev/pytest/blob/9.0.1/src/_pytest/fixtures.py#L1852-L1880>
/// - Registration order: <https://github.com/pytest-dev/pytest/blob/9.0.1/src/_pytest/fixtures.py#L1788-L1797>
/// - Fixture selection: <https://github.com/pytest-dev/pytest/blob/9.0.1/src/_pytest/fixtures.py#L583-L599>
fn select_fixtures<'db>(
    exposures: &[(&Name, &FixtureExposure<'db>)],
    overrider: Option<Overrider<'db>>,
) -> FoundFixtures<'db> {
    let holding: FxHashSet<&Name> = exposures
        .iter()
        .filter(|(_, exposure)| {
            overrider.is_some_and(|overrider| overrider.fixture() == exposure.fixture)
        })
        .map(|(attribute, _)| *attribute)
        .collect();
    let asking = match overrider {
        Some(Overrider::Nearest(_)) => holding.iter().max(),
        Some(Overrider::Outermost(_)) => holding.iter().min(),
        Some(Overrider::Passed(_)) | None => None,
    };
    let selected = exposures
        .iter()
        .map(|(attribute, _)| *attribute)
        .filter(|attribute| !holding.contains(attribute))
        .filter(|attribute| asking.is_none_or(|asking| attribute < asking))
        .max();
    let mut fixtures = FoundFixtures::default();
    for (attribute, exposure) in exposures {
        if Some(*attribute) != selected {
            continue;
        }
        let found = fixtures.entry(exposure.fixture).or_default();
        if !found.contains(exposure) {
            found.push((*exposure).clone());
        }
    }
    fixtures
}

/// what `value`, assigned in a class body by `definition`, gives pytest when it reads the class's
/// attribute: what a `staticmethod` holds, or `value` itself
///
/// ```py
/// class TestGroup:
///     resource = staticmethod(make_resource)  # the fixture `make_resource`, under `resource`
/// ```
///
/// a new shape this reads must also be read by [`names`], which narrows lookups by it
fn unwrap_static_method<'a>(
    db: &dyn Db,
    definition: Definition<'_>,
    value: &'a ast::Expr,
) -> &'a ast::Expr {
    if definition.scope(db).node(db).scope_kind() == ScopeKind::Class
        && let ast::Expr::Call(call) = value
        && let [held] = &*call.arguments.args
        && call.arguments.keywords.is_empty()
        && matches!(
            definition_expression_type(db, definition, &call.func),
            Type::ClassLiteral(class) if class.is_known(db, KnownClass::Staticmethod)
        )
    {
        held
    } else {
        value
    }
}

/// Returns a fixture declaration for a function with a recognized fixture decorator, or for an
/// assignment that applies the decorator by calling it.
///
/// reading the decorators may compare the function's signature, and a return type recovered from
/// the body asks what the fixtures its parameters request provide, which may ask what the tests of
/// a node use and so which plugin bindings hold fixtures. no declaration is the fixpoint's start
///
/// a new shape this reads must also be read by [`names`], which narrows lookups by it
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| None,
    heap_size = ruff_memory_usage::heap_size,
)]
pub(super) fn fixture_declaration<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<FixtureDeclaration<'db>> {
    let _home = super::project::HomeComputation::enter("pytest::fixtures::fixture_declaration");
    let function_ref = match definition.kind(db) {
        DefinitionKind::Function(function_ref) => function_ref,
        DefinitionKind::Assignment(assignment) => {
            let module = parsed_module(db, definition.python_file(db)).load(db);
            let value = unwrap_static_method(db, definition, assignment.value(&module));
            let application = fixture_application(db, definition.program_file(db), value)?;
            return Some(FixtureDeclaration {
                definition,
                name: application.name,
                for_asyncio: application.for_asyncio,
                autouse: application.autouse,
                scope: application.scope,
            });
        }
        _ => return None,
    };

    // Use the indexed flag to avoid reparsing the file if its AST was cleared after checking.
    if !function_ref.has_decorators() {
        return None;
    }

    let inference = function_known_decorators(db, definition);
    let is_fixture_decorator = |ty: Type<'db>| {
        ty.as_function_literal()
            .and_then(|function| function.known(db))
            .is_some_and(KnownFunction::declares_pytest_fixture)
    };

    // Reject declarations for which cached data from inference can rule out the required fixture
    // decorator. This allows us to avoid unnecessary reparsing when the previously checked AST has
    // been discarded.
    if !inference
        .expression_types()
        .any(|(_, ty)| is_fixture_decorator(ty))
    {
        return None;
    }

    let module = parsed_module(db, definition.python_file(db)).load(db);
    let function = function_ref.node(&module);
    let position = exposed_decorator(db, definition, function)?;
    let expression = &function.decorator_list.get(position)?.expression;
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

    let expression_type = |expression: &ast::Expr| inference.expression_type(expression);
    let name = arguments.map_or(FixtureName::Default, |arguments| {
        fixture_name_from_arguments(db, arguments, &expression_type)
    });
    // a decorator called with no function takes every argument by keyword
    let autouse = arguments.map_or(Autouse::No, |arguments| {
        fixture_autouse(arguments, 0, &expression_type)
    });
    let scope = arguments.map_or(DeclaredScope::Known(FixtureScope::Function), |arguments| {
        fixture_scope(db, arguments, 0, &expression_type)
    });
    Some(FixtureDeclaration {
        definition,
        name,
        for_asyncio: known == KnownFunction::PytestAsyncioFixture,
        autouse,
        scope,
    })
}

/// The fixture decorator applied by a call rather than as a decorator.
struct FixtureApplication<'ast> {
    /// The fixture's public name.
    name: FixtureName,
    /// The function the decorator wraps.
    function: &'ast ast::Expr,
    /// whether the decorator is pytest-asyncio's
    for_asyncio: bool,
    autouse: Autouse,
    scope: DeclaredScope,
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
///
/// a new shape this reads must also be read by [`names`], which narrows lookups by it
fn fixture_application<'db, 'ast>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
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
        && let Some(decorator) = imported_fixture_decorator(db, file, &marker.func)
    {
        return Some(FixtureApplication {
            name: literal_fixture_name(&marker.arguments),
            function,
            for_asyncio: decorator == KnownFunction::PytestAsyncioFixture,
            autouse: fixture_autouse(&marker.arguments, 0, &|_| None),
            scope: fixture_scope(db, &marker.arguments, 0, &|_| None),
        });
    }

    // `fixture(function, ...)`
    let decorator = imported_fixture_decorator(db, file, &call.func)?;
    Some(FixtureApplication {
        name: literal_fixture_name(&call.arguments),
        function,
        for_asyncio: decorator == KnownFunction::PytestAsyncioFixture,
        autouse: fixture_autouse(&call.arguments, 1, &|_| None),
        scope: fixture_scope(db, &call.arguments, 1, &|_| None),
    })
}

/// returns the fixture decorator `expression` is, written as an imported name or as an attribute of
/// an imported module: pytest's, or pytest-asyncio's
fn imported_fixture_decorator<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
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
    let Type::FunctionLiteral(function) = imported_value(db, file, root, attribute)? else {
        return None;
    };
    function
        .known(db)
        .filter(|known| known.declares_pytest_fixture())
}

/// returns the value an import binds to `root` in the module `file`, or the value of `attribute` in
/// the module that it binds
fn imported_value<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    root: &ast::ExprName,
    attribute: Option<&Name>,
) -> Option<Type<'db>> {
    let import = end_of_scope_definition(db, file, &root.id)?;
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
///
/// a new shape this reads must also be read by [`names`], which narrows lookups by it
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
/// `staticmethod` above it, or a `staticmethod` or `classmethod` below it, or the function an
/// assignment applies the fixture decorator to. Decorators that give back what they are given (see
/// [`gives_back_its_argument`]) may be anywhere among them
///
/// A decorator below the fixture's changes what the fixture calls, so the function's own
/// annotations no longer say what the fixture provides. pytest calls the function a `staticmethod`
/// or `classmethod` holds through the descriptor, unbound or bound to the class, which returns what
/// the function does
///
/// answering infers the fixture's definition, which applies its decorator to the function's
/// signature, and a return type recovered from the body asks what the fixtures its parameters
/// request provide, so fixtures that request each other meet in a cycle. no function is the right
/// thing to start that fixpoint from: a fixture whose function is not known provides nothing
/// known, which only leaves the parameters that request it unchecked, and the function a
/// declaration wraps does not depend on what any body infers to, so the next iteration settles
#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| None)]
pub(super) fn fixture_function<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<FunctionType<'db>> {
    let _home = super::project::HomeComputation::enter("pytest::fixtures::fixture_function");
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let (function, applied) = match definition.kind(db) {
        DefinitionKind::Function(function) => {
            let position = exposed_decorator(db, definition, function.node(&module))?;
            (definition, position + 1)
        }
        DefinitionKind::Assignment(assignment) => {
            let value = unwrap_static_method(db, definition, assignment.value(&module));
            let application = fixture_application(db, definition.program_file(db), value)?;
            let name = application.function.as_name_expr()?;
            let function = end_of_scope_definition(db, definition.program_file(db), &name.id)?;
            (function, 0)
        }
        _ => return None,
    };
    let DefinitionKind::Function(function_ref) = function.kind(db) else {
        return None;
    };
    let node = function_ref.node(&module);
    let mut below = node
        .decorator_list
        .get(applied..)?
        .iter()
        .filter(|decorator| !gives_back_its_argument(db, function, decorator));
    let holds_function = match below.next() {
        None => true,
        // pytest reads the fixture's function through a `staticmethod` or `classmethod` below the
        // fixture's decorator
        Some(decorator) => {
            applied > 0
                && function.scope(db).node(db).scope_kind() == ScopeKind::Class
                && is_method_descriptor(db, function, decorator)
                && below.next().is_none()
        }
    };
    if !holds_function {
        return None;
    }
    infer_definition_types(db, function).function_type(function)
}

/// returns whether `decorator` of the function `definition` defines gives back the very object it is
/// given. `abc.abstractmethod`, `typing.override`, `typing.final` and `typing.no_type_check` set an
/// attribute on it at most, so pytest finds the fixture they are given, and calls the function they
/// are given, as if they were not there. `abstractmethod` raises where it is given a `staticmethod`
/// or `classmethod`, and then the module holds no fixture at all. a `.by` modifier is written as one
/// of them, or as nothing. `abstract` also puts a wrapper around the method, which matters only
/// while the class is abstract, and pytest collects no test from an abstract class
pub(super) fn gives_back_its_argument<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    decorator: &ast::Decorator,
) -> bool {
    match &decorator.expression {
        ast::Expr::Name(name)
            if name.ctx == ast::ExprContext::Invalid
                && definition
                    .program_file(db)
                    .file(db)
                    .source_type(db)
                    .is_basedpython() =>
        {
            matches!(
                name.id.as_str(),
                "abstract" | "final" | "open" | "override" | "public"
            )
        }
        expression => matches!(
            function_known_decorators(db, definition).expression_type(expression),
            Some(Type::FunctionLiteral(decorator))
                if matches!(
                    decorator.known(db),
                    Some(
                        KnownFunction::AbstractMethod
                            | KnownFunction::Abstract
                            | KnownFunction::Final
                            | KnownFunction::NoTypeCheck
                            | KnownFunction::Override
                    )
                )
        ),
    }
}

/// the position of the decorator of `function`, which `definition` defines, whose result pytest
/// finds as the attribute: the outermost one that does not give back what it is given (see
/// [`gives_back_its_argument`]), or the next where that is the `staticmethod` of a method. reading
/// the attribute off the class goes through that descriptor, to what it holds:
///
/// ```py
/// class LegacyTmpdirPlugin:
///     @staticmethod
///     @fixture
///     def tmpdir(): ...
/// ```
fn exposed_decorator<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    function: &ast::StmtFunctionDef,
) -> Option<usize> {
    let mut making = function
        .decorator_list
        .iter()
        .enumerate()
        .filter(|(_, decorator)| !gives_back_its_argument(db, definition, decorator));
    let (position, decorator) = making.next()?;
    if definition.scope(db).node(db).scope_kind() == ScopeKind::Class
        && is_static_method_decorator(db, definition, decorator)
    {
        return making.next().map(|(position, _)| position);
    }
    Some(position)
}

/// the callable pytest calls for the fixture the function `definition` defines declares where
/// decorators below the fixture's stand between it and the function: what applying them to the
/// function gives, innermost first, as the module does. `None` where no decorator is below the
/// fixture's, where a `staticmethod` or `classmethod` is, which makes what pytest reads the
/// fixture's function through a descriptor, or where a decorator cannot be called with what it is
/// given
///
/// an installed plugin's function without a return type gives nothing, as no fixture's body is
/// read in third-party code
pub(super) fn decorated_fixture_callable<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    source: super::FixtureSource,
) -> Option<Type<'db>> {
    let DefinitionKind::Function(function_ref) = definition.kind(db) else {
        return None;
    };
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let node = function_ref.node(&module);
    if matches!(source, super::FixtureSource::InstalledPlugin) && node.returns.is_none() {
        return None;
    }
    let below = node
        .decorator_list
        .get(exposed_decorator(db, definition, node)? + 1..)?;
    if below.is_empty()
        || (definition.scope(db).node(db).scope_kind() == ScopeKind::Class
            && below
                .iter()
                .any(|decorator| is_method_descriptor(db, definition, decorator)))
    {
        return None;
    }
    let inference = infer_definition_types(db, definition);
    let mut callable = Type::FunctionLiteral(inference.function_type(definition)?);
    for decorator in below.iter().rev() {
        if gives_back_its_argument(db, definition, decorator) {
            continue;
        }
        callable = inference
            .expression_type(&decorator.expression)
            .try_call(db, env, &CallArguments::positional([callable]))
            .ok()?
            .return_type(db, env);
    }
    Some(callable)
}

/// the names of every parameter of the function the fixture `definition` declares calls, read off
/// its `def`, or `None` when that function is not known from the declaration: what a test using the
/// fixture may have it ask for, whichever decorators stand between
pub(super) fn declared_parameter_names<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<Vec<Name>> {
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let function = match definition.kind(db) {
        DefinitionKind::Function(_) => definition,
        DefinitionKind::Assignment(assignment) => {
            let value = unwrap_static_method(db, definition, assignment.value(&module));
            let application = fixture_application(db, definition.program_file(db), value)?;
            let name = application.function.as_name_expr()?;
            end_of_scope_definition(db, definition.program_file(db), &name.id)?
        }
        _ => return None,
    };
    let DefinitionKind::Function(function) = function.kind(db) else {
        return None;
    };
    Some(
        function
            .node(&module)
            .parameters
            .iter()
            .map(|parameter| parameter.name().id.clone())
            .collect(),
    )
}

/// returns whether the function `definition` defines is a method of a class that pytest calls
/// bound to what it reads the method off, an instance of the class or the class itself: a method
/// no `staticmethod` decorates
pub(super) fn binds_receiver<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    function: &ast::StmtFunctionDef,
) -> bool {
    definition.scope(db).node(db).scope_kind() == ScopeKind::Class
        && !function
            .decorator_list
            .iter()
            .any(|decorator| is_static_method_decorator(db, definition, decorator))
}

/// returns whether `decorator` of the function `definition` defines is `staticmethod` or
/// `classmethod`
fn is_method_descriptor<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    decorator: &ast::Decorator,
) -> bool {
    matches!(
        function_known_decorators(db, definition).expression_type(&decorator.expression),
        Some(Type::ClassLiteral(class))
            if class.is_known(db, KnownClass::Staticmethod)
                || class.is_known(db, KnownClass::Classmethod)
    )
}

/// returns whether `decorator` of the function `definition` defines is `staticmethod`
fn is_static_method_decorator<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    decorator: &ast::Decorator,
) -> bool {
    matches!(
        function_known_decorators(db, definition).expression_type(&decorator.expression),
        Some(Type::ClassLiteral(class)) if class.is_known(db, KnownClass::Staticmethod)
    )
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
///
/// a new shape this reads must also be read by [`names`], which narrows lookups by it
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
        DefinitionKind::Assignment(assignment) if fixture_declaration(db, definition).is_none() => {
            // `alias = resource`: pytest finds the fixture again under `alias`, unless its
            // decorator names it
            aliased_exposures(db, definition)
                .iter()
                .filter_map(|(source, _)| {
                    let declaration = fixture_declaration(db, source.fixture).as_ref()?;
                    FixtureExposure::new(
                        symbol_name,
                        definition,
                        declaration,
                        Some(source.local_binding),
                    )
                })
                .collect()
        }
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

/// the exposures of the name the assignment `definition` binds its target to, `resource` in
/// `alias = resource`, or in `alias = staticmethod(resource)` in a class body, each with whether
/// the target holds the fixture in a `staticmethod`. empty where it assigns anything else
///
/// a class gives back what one `staticmethod` holds, so one that holds another gives no fixture:
///
/// ```py
/// class TestIt:
///     held = staticmethod(resource)
///     alias = held  # the fixture
///     nothing = staticmethod(held)  # a `staticmethod`
/// ```
///
/// an alias in a loop may read itself, which gives nothing until another binding does
#[salsa::tracked(
    returns(deref),
    cycle_initial = |_, _, _, _| Box::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn aliased_exposures<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Box<[(FixtureExposure<'db>, bool)]> {
    let _home = super::project::HomeComputation::enter("pytest::fixtures::aliased_exposures");
    let DefinitionKind::Assignment(assignment) = definition.kind(db) else {
        return Box::default();
    };
    let parsed = parsed_module(db, definition.python_file(db)).load(db);
    let value = assignment.value(&parsed);
    let ast::Expr::Name(source) = unwrap_static_method(db, definition, value) else {
        return Box::default();
    };
    let wraps = !value.is_name_expr();
    exposures_read_by(db, definition.program_file(db), source)
        .into_iter()
        .filter_map(|exposure| {
            let is_wrapped = aliased_exposures(db, exposure.local_binding)
                .iter()
                .any(|(held, is_wrapped)| *is_wrapped && held.fixture == exposure.fixture);
            (!(wraps && is_wrapped)).then_some((exposure, wraps || is_wrapped))
        })
        .collect()
}

/// how much of what an alias may hold is read (see [`alias_reading`])
#[derive(Clone, Copy, Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
enum AliasReading {
    /// all of it, or the definition is no alias
    Read,
    /// one of the bindings that reach the alias may hold a fixture that is not read
    Unread,
    /// something other than the bindings that reach the alias may have bound its source before it
    Rebound,
    /// a `staticmethod` in another, which is no fixture
    Nested,
}

/// whether the name the alias `definition` reads (see [`aliased_exposures`]) may hold a fixture
/// there that the checker does not read, as a lookup of the name itself would find one that is not
/// read: the alias then holds what is not read either
///
/// ```py
/// globals()["made"] = make_fixture()
/// exposed = made  # not the `made` the module binds
/// ```
///
/// an alias in a loop may read itself, which is unread only through another binding
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| AliasReading::Read,
    heap_size = ruff_memory_usage::heap_size,
)]
fn alias_reading<'db>(db: &'db dyn Db, definition: Definition<'db>) -> AliasReading {
    let _home = super::project::HomeComputation::enter("pytest::fixtures::alias_reading");
    let DefinitionKind::Assignment(assignment) = definition.kind(db) else {
        return AliasReading::Read;
    };
    let file = definition.program_file(db);
    let parsed = parsed_module(db, definition.python_file(db)).load(db);
    let value = assignment.value(&parsed);
    let ast::Expr::Name(source) = unwrap_static_method(db, definition, value) else {
        return AliasReading::Read;
    };
    let scope = definition.scope(db);
    let may_read_module =
        scope.node(db).scope_kind().is_module() || reads_module_name(db, scope, source);
    if may_read_module {
        let unbound = unbound_fixtures(db, file);
        if unbound.may_rebind(&source.id)
            || unbound.unread.names.contains(&source.id)
            || unbound
                .unread
                .patterns
                .iter()
                .any(|pattern| pattern.matches(&source.id))
        {
            return AliasReading::Rebound;
        }
    }
    let Some(use_id) = try_scoped_use_id(db, file, ast::ExprRef::Name(source)) else {
        return AliasReading::Read;
    };
    let may_hold_fixture = |binding: Definition<'db>| {
        fixture_declaration(db, binding).is_some()
            || !exposures_contributed_by_definition(db, binding, &source.id).is_empty()
            || !matches!(unread_binding(db, binding), UnreadBinding::NotAFixture)
    };
    let use_def = use_def_map(db, scope);
    let resolution = end_of_scope_resolution(db, scope, use_def.bindings_at_use(use_id));
    let is_wrapped = |binding: &Definition<'db>| {
        let held = aliased_exposures(db, *binding);
        !held.is_empty() && held.iter().all(|(_, is_wrapped)| *is_wrapped)
    };
    if !value.is_name_expr()
        && !may_read_module
        && !resolution.definitions().is_empty()
        && resolution.definitions().iter().all(is_wrapped)
    {
        return AliasReading::Nested;
    }
    let mut reading = AliasReading::Read;
    for binding in resolution.definitions().iter().copied() {
        if is_type_checking_only(db, binding) {
            // pytest reads what another binding gave the name, which the checker does not
            if let Some(symbol) = binding.place(db).as_symbol()
                && use_def
                    .reachable_symbol_bindings(symbol)
                    .filter_map(|other| other.binding.definition())
                    .any(|other| !is_type_checking_only(db, other) && may_hold_fixture(other))
            {
                return AliasReading::Rebound;
            }
            continue;
        }
        match unread_definition(db, binding, &source.id) {
            UnreadDefinition::Read | UnreadDefinition::Unread(UnreadBinding::NotAFixture) => {}
            UnreadDefinition::Unnamed { .. }
            | UnreadDefinition::Pattern { .. }
            | UnreadDefinition::Unread(UnreadBinding::OwnName | UnreadBinding::AnyName) => {
                reading = AliasReading::Unread;
            }
        }
    }
    reading
}

/// whether `scope`, a class body, may read `name` from outside itself, as it reads a name it has
/// not bound yet: `made` in `made = staticmethod(made)`
fn reads_module_name<'db>(db: &'db dyn Db, scope: ScopeId<'db>, name: &ast::ExprName) -> bool {
    scope.node(db).scope_kind().is_class()
        && try_scoped_use_id(db, scope.program_file(db), ast::ExprRef::Name(name)).is_some_and(
            |use_id| {
                reaching_boundness(
                    db,
                    &ProgramEnvironment::from_scope(scope),
                    use_def_map(db, scope).bindings_at_use(use_id),
                )
                .1
            },
        )
}

/// the first name in a class body of `file` that reads `fixture` as the module's `name`, in an alias
/// (see [`aliased_exposures`]) where the class binds the name too:
///
/// ```py
/// class TestIt:
///     made = staticmethod(made)
/// ```
///
/// the two are different names spelled alike, and nothing but the order tells them apart
pub(super) fn class_alias_of_module_name<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    fixture: Definition<'db>,
    name: &Name,
) -> Option<FileRange> {
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    semantic_index(db, file)
        .scope_ids()
        .filter(|scope| {
            let table = place_table(db, *scope);
            scope.node(db).scope_kind().is_class()
                && table
                    .symbol_id(name)
                    .is_some_and(|symbol| table.symbol(symbol).is_bound())
        })
        .flat_map(|scope| use_def_map(db, scope).definitions_with_usage())
        .find_map(|(_, definition, _)| {
            let DefinitionKind::Assignment(assignment) = definition.kind(db) else {
                return None;
            };
            let value = unwrap_static_method(db, definition, assignment.value(&parsed));
            let source = value.as_name_expr().filter(|source| source.id == *name)?;
            (reads_module_name(db, definition.scope(db), source)
                && aliased_exposures(db, definition)
                    .iter()
                    .any(|(exposure, _)| exposure.fixture == fixture))
            .then(|| FileRange::new(file.file(db), source.range()))
        })
}

/// the exposures `name` holds where `file` reads it. a binding after the read changes nothing:
///
/// ```py
/// @pytest.fixture
/// def resource() -> int: ...
///
/// alias = resource  # the `int`
///
/// @pytest.fixture
/// def resource() -> str: ...
/// ```
///
/// a class body reads a name it may not have bound yet from the module, as the module is where the
/// class is defined. a function is taken to run once the module has, and the checker records nothing
/// for a read it does not reach: both are given what the scope holds at its end
fn exposures_read_by<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: &ast::ExprName,
) -> Vec<FixtureExposure<'db>> {
    let index = semantic_index(db, file);
    let expression = ast::ExprRef::Name(name);
    let module = global_scope(db, file);
    let at_end_of =
        |scope| fixture_exposures_for_name_in_scope(db, scope, name.id.clone()).to_vec();
    let (Some(scope), Some(use_id)) = (
        index.try_expression_scope_id(&expression),
        try_scoped_use_id(db, file, expression),
    ) else {
        return at_end_of(module);
    };
    let scope = scope.to_scope_id(db, file);
    if !matches!(
        scope.node(db).scope_kind(),
        ScopeKind::Module | ScopeKind::Class
    ) {
        return at_end_of(module);
    }
    let env = ProgramEnvironment::from_scope(scope);
    let from_bindings = |bindings| {
        let resolution =
            DefinitionResolution::from_bindings_assuming_calls_return(db, &env, bindings);
        fixture_exposures_from_symbol_definitions(db, &name.id, resolution.definitions())
    };
    let symbol = place_table(db, scope)
        .symbol_id(&name.id)
        .map(|symbol| place_table(db, scope).symbol(symbol));
    let use_def = use_def_map(db, scope);
    let (is_bound, may_be_unbound) = reaching_boundness(db, &env, use_def.bindings_at_use(use_id));
    if !is_bound && !may_be_unbound {
        return at_end_of(if symbol.is_some_and(Symbol::is_bound) {
            scope
        } else {
            module
        });
    }
    let mut exposures = from_bindings(use_def.bindings_at_use(use_id));
    if may_be_unbound
        && scope != module
        && let Some(symbol) = symbol
    {
        let snapshot = index.enclosing_snapshot(
            db,
            module.file_scope_id(db),
            PlaceExprRef::Symbol(symbol),
            scope.file_scope_id(db),
        );
        exposures.extend(match snapshot {
            EnclosingSnapshotResult::FoundBindings(bindings) => from_bindings(bindings),
            _ => at_end_of(module),
        });
    }
    exposures
}

/// whether one of `bindings` may bind the name where it is read, and whether it may be unbound
/// there, with every call before them taken to return, as [`end_of_scope_resolution`] does
fn reaching_boundness<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    mut bindings: BindingWithConstraintsIterator<'db, 'db>,
) -> (bool, bool) {
    let (mut is_bound, mut may_be_unbound) = (false, false);
    while let Some(binding) = bindings.next() {
        if evaluate_assuming_calls_return(
            db,
            env,
            bindings.reachability_constraints(),
            bindings.predicates(),
            binding.reachability_constraint,
        )
        .is_always_false()
        {
            continue;
        }
        if matches!(binding.binding, DefinitionState::Defined(_)) {
            is_bound = true;
        } else {
            may_be_unbound = true;
        }
    }
    (is_bound, may_be_unbound)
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
    let _home =
        super::project::HomeComputation::enter("pytest::fixtures::source_scopes_for_lexical_path");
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
    let _home = super::project::HomeComputation::enter(
        "pytest::fixtures::fixture_exposures_for_name_in_scope",
    );
    let Some(symbol) = place_table(db, scope).symbol_id(name.as_str()) else {
        return Box::default();
    };

    let resolution = end_of_scope_resolution(
        db,
        scope,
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
    let Some(imported_module) =
        resolve_module_for_import_from(db, program_file.as_importing_file(db), import)
    else {
        return Vec::new();
    };

    // The standard library doesn't provide pytest fixtures, so no need to look any further.
    if imported_module
        .search_path(db)
        .is_some_and(SearchPath::is_standard_library)
    {
        return Vec::new();
    }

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

/// classifies the `autouse` argument of a call of a fixture decorator that passes `function_arguments`
/// positional arguments, the function to declare a fixture of or none. every other argument is
/// keyword-only, and `**` may pass `autouse` too
fn fixture_autouse<'db>(
    arguments: &ast::Arguments,
    function_arguments: usize,
    expression_type: &impl Fn(&ast::Expr) -> Option<Type<'db>>,
) -> Autouse {
    if arguments.args.len() > function_arguments
        || arguments.args.iter().any(ast::Expr::is_starred_expr)
        || arguments
            .keywords
            .iter()
            .any(|keyword| keyword.arg.is_none())
    {
        return Autouse::Unknown;
    }
    let Some(keyword) = arguments.find_keyword("autouse") else {
        return Autouse::No;
    };
    let value = match &keyword.value {
        ast::Expr::BooleanLiteral(literal) => Some(literal.value),
        value => expression_type(value).and_then(Type::as_bool_literal),
    };
    match value {
        Some(true) => Autouse::Yes,
        Some(false) => Autouse::No,
        None => Autouse::Unknown,
    }
}

/// classifies the `scope` argument of a call of a fixture decorator that passes `function_arguments`
/// positional arguments, as [`fixture_autouse`] reads `autouse`. a scope is known only where the
/// argument's type is one string literal pytest takes for a scope: a callable decides the scope as
/// pytest registers the fixture
fn fixture_scope<'db>(
    db: &'db dyn Db,
    arguments: &ast::Arguments,
    function_arguments: usize,
    expression_type: &impl Fn(&ast::Expr) -> Option<Type<'db>>,
) -> DeclaredScope {
    if arguments.args.len() > function_arguments
        || arguments.args.iter().any(ast::Expr::is_starred_expr)
        || arguments
            .keywords
            .iter()
            .any(|keyword| keyword.arg.is_none())
    {
        return DeclaredScope::Unknown;
    }
    let Some(keyword) = arguments.find_keyword("scope") else {
        return DeclaredScope::Known(FixtureScope::Function);
    };
    let scope = match &keyword.value {
        ast::Expr::StringLiteral(literal) => FixtureScope::from_user(literal.value.to_str()),
        value => expression_type(value)
            .and_then(Type::as_string_literal)
            .and_then(|literal| FixtureScope::from_user(literal.value(db))),
    };
    scope.map_or(DeclaredScope::Unknown, DeclaredScope::Known)
}

/// Classifies the `name` argument to a fixture decorator.
///
/// a new shape this reads must also be read by [`names`], which narrows lookups by it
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
        Annotation, Diagnostic, DiagnosticId, DisplayDiagnosticConfig, ProgramIdentity, Severity,
        SubDiagnostic, SubDiagnosticSeverity,
    };
    use ruff_db::files::system_path_to_file;
    use ruff_db::parsed::parsed_module;
    use ruff_db::system::{DbWithWritableSystem, SystemPathBuf};
    use ruff_python_ast as ast;
    use ruff_python_trivia::textwrap::dedent;
    use ruff_text_size::Ranged;
    use ty_python_core::definition::Definition;
    use ty_python_core::scope::ScopeKind;
    use ty_python_core::{global_scope, place_table, semantic_index};

    use super::super::closure::fixture_closure;
    use super::super::plugins::{AwaitedFixtures, AwaitedKinds, UnreadablePlugin, session_plugins};
    use super::Name;
    use super::{
        FixtureBinding, FixtureExposure, FixtureNameSource, PluginFixtures,
        end_of_scope_definition, fixture_bindings_for_parameter, fixture_exposures_for_definition,
        plugin_fixtures, pytest_global_plugin_files, unread_fixtures,
    };
    use crate::Db as _;
    use crate::db::tests::{TestDb, TestDbBuilder};
    use crate::types::{ProgramEnvironment, binding_type, infer_definition_types};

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

        assert_snapshot!(service.fixture_resolution("database"), @"No fixture resolved for parameter `database`");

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
    fn resolves_pytest_asyncio_fixtures_and_dependencies() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/.venv/lib/python3.13/site-packages/pytest_asyncio/__init__.pyi",
                    "from .plugin import fixture as fixture",
                ),
                (
                    "/.venv/lib/python3.13/site-packages/pytest_asyncio/plugin.pyi",
                    "def fixture(*args, **kwargs): ...",
                ),
                (
                    "/src/test_example.py",
                    r#"
                    import pytest_asyncio
                    from pytest_asyncio import fixture as async_fixture

                    @pytest_asyncio.fixture
                    async def connection(): ...

                    @async_fixture(name="client")
                    async def make_client(connection): ...

                    async def test_request(client): ...
                    "#,
                ),
            ],
        );

        test.function("make_client").assert_fixture(
            "connection",
            "/src/test_example.py",
            "connection",
        );
        test.function("test_request").assert_fixture(
            "client",
            "/src/test_example.py",
            "make_client",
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
    fn resolves_fixture_dependencies_for_the_tests_that_use_the_fixture() {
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
          --> src/test_example.py:12:9
           |
        12 |     def dependency(self): ...
           |         ----------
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

        assert_snapshot!(test_use.fixture_resolution("outside_root"), @"
        info[pytest-fixture]: Resolve fixture for parameter
         --> src/tests/test_example.py:5:5
          |
        5 |     outside_root,
          |     ^^^^^^^^^^^^ fixture requested here
        info: Found 1 fixture
         --> conftest.py:5:5
          |
        5 | def outside_root(): ...
          |     ------------
        ");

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
    fn resolves_conftest_fixtures_outside_the_project_root() {
        let test = PytestTestCase::with_files_and_src_roots(
            "/shared/test_example.py",
            &[
                (
                    "/shared/conftest.py",
                    "
                    import pytest

                    @pytest.fixture
                    def resource(): ...
                    ",
                ),
                ("/shared/test_example.py", "def test_use(resource): ..."),
            ],
            vec![SystemPathBuf::from("/shared")],
        );

        test.function("test_use")
            .assert_fixture("resource", "/shared/conftest.py", "resource");
    }

    #[test]
    fn resolves_pytest_plugins_registered_above_the_import_root() {
        let test = PytestTestCase::with_files_and_src_roots(
            "/src/tests/test_example.py",
            &[
                ("/src/conftest.py", r#"pytest_plugins = ["resources"]"#),
                ("/src/tests/conftest.py", ""),
                (
                    "/src/tests/resources.py",
                    r#"
import pytest

@pytest.fixture
def resource(): ...
"#,
                ),
                ("/src/tests/test_example.py", "def test_use(resource): ..."),
            ],
            vec![SystemPathBuf::from("/src/tests")],
        );

        test.function("test_use")
            .assert_fixture("resource", "/src/tests/resources.py", "resource");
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
    fn resolves_conftest_by_fixtures() {
        let test = PytestTestCase::with_files(
            "/src/tests/test_example.py",
            &[
                (
                    "/src/tests/conftest.by",
                    r#"
import pytest

@pytest.fixture
def from_by(): ...
"#,
                ),
                ("/src/tests/test_example.py", "def test_use(from_by): ..."),
            ],
        );

        test.function("test_use")
            .assert_fixture("from_by", "/src/tests/conftest.by", "from_by");
    }

    #[test]
    fn loads_no_conftest_above_the_configuration_directory() {
        let test = PytestTestCase::with_files(
            "/src/tests/test_example.py",
            &[
                (
                    "/conftest.py",
                    r#"
import pytest

@pytest.fixture
def above(): ...
"#,
                ),
                (
                    "/src/conftest.py",
                    r#"
import pytest

@pytest.fixture
def inside(): ...
"#,
                ),
                ("/src/pytest.ini", "[pytest]\n"),
                (
                    "/src/tests/test_example.py",
                    "def test_use(above, inside): ...",
                ),
            ],
        );

        let test_use = test.function("test_use");
        assert_snapshot!(
            test_use.fixture_resolution("above"),
            @"No fixture resolved for parameter `above`"
        );
        test_use.assert_fixture("inside", "/src/conftest.py", "inside");
    }

    #[test]
    fn a_hook_parametrization_shadows_the_fixtures_of_its_name() {
        let test = PytestTestCase::with_files(
            "/src/tests/test_example.py",
            &[
                (
                    "/src/tests/conftest.py",
                    r#"
import pytest

@pytest.fixture
def value(): ...

def pytest_generate_tests(metafunc):
    metafunc.parametrize("value", [1])
"#,
                ),
                ("/src/tests/test_example.py", "def test_use(value): ..."),
            ],
        );

        assert_snapshot!(
            test.function("test_use").fixture_resolution("value"),
            @"No fixture resolved for parameter `value`"
        );
    }

    #[test]
    fn editing_fixture_decorators_updates_the_inferred_parameter_type() {
        let mut test = PytestTestCase::new("/src/test_example.py", "def test_use(resource): ...");

        for (name, decorator, expected) in [
            ("resource", "", "str"),
            ("resource", "@wrap", "bytes"),
            // no fixture binds the parameter, which keeps its own anonymous type
            ("other", "@wrap", "resource@test_use"),
        ] {
            test.write_file(
                "/src/conftest.py",
                &format!(
                    r#"
                    from typing import Callable
                    import pytest

                    def wrap(fn: Callable[[], str]) -> Callable[[], bytes]: ...

                    @pytest.fixture(name="{name}")
                    {decorator}
                    def provide() -> str: ...
                    "#
                ),
            );
            assert_eq!(
                test.function("test_use").parameter_type("resource"),
                expected,
                "fixture name {name:?}, decorator {decorator:?}",
            );
        }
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
            def make_hook(): ...

            pytest_generate_tests = make_hook()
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
            Some(requester),
        ) {
            PluginFixtures::Found(_) => "found",
            PluginFixtures::Missing => "missing",
            PluginFixtures::Undetermined(_) => "undetermined",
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
        assert!(unread_fixtures(db, global_scope(db, conftest)).may_expose("_function_runner"));
        assert!(!unread_fixtures(db, global_scope(db, conftest)).may_expose("_function_runer"));
        assert!(!unread_fixtures(db, global_scope(db, conftest)).may_expose("runner"));
        assert!(unread_fixtures(db, global_scope(db, module)).may_expose("gadget"));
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

    /// a plugin's fixture is set up for any test of any session that registers the plugin, so what
    /// its request resolves to beyond the plugin's own module depends on the test, which the
    /// plugin cannot know
    #[test]
    fn leaves_plugin_fixture_dependencies_on_other_plugins_unresolved() {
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

        assert_snapshot!(
            test.function("consumer").fixture_resolution("resource"),
            @"No fixture resolved for parameter `resource`"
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

    /// which asynchronous fixtures the plugins of the session of `test`'s main file are known to
    /// await
    fn awaited_fixtures(test: &PytestTestCase) -> AwaitedFixtures {
        let file = system_path_to_file(&test.db, test.path).expect("test file exists");
        session_plugins(&test.db, test.db.program_file(file))[0].awaited_fixtures()
    }

    /// basedpython: a `pytest_fixture_setup` of another plugin, which is not a wrapper, leaves the
    /// fixtures pytest-asyncio awaits known, as pytest passes the test the value cached on the
    /// fixture's definition rather than the hook's result. the plugin is not anyio's though it is
    /// registered under anyio's name
    #[test]
    fn another_fixture_setup_hook_leaves_awaited_fixtures_known() {
        for entry_point in [
            "[pytest11]\nhooks = hooks.pytest_plugin\n",
            "[pytest11]\nanyio = hooks.pytest_plugin\n",
        ] {
            let test = PytestTestCase::with_files(
                "/src/test_example.py",
                &[
                    (
                        "/.venv/lib/python3.13/site-packages/pytest_asyncio/__init__.py",
                        "",
                    ),
                    (
                        "/.venv/lib/python3.13/site-packages/pytest_asyncio/plugin.py",
                        "def fixture(fixture_function=None, **kwargs): ...",
                    ),
                    (
                        "/.venv/lib/python3.13/site-packages/pytest_asyncio-1.0.dist-info/entry_points.txt",
                        "[pytest11]\nasyncio = pytest_asyncio.plugin\n",
                    ),
                    ("/.venv/lib/python3.13/site-packages/hooks/__init__.py", ""),
                    (
                        "/.venv/lib/python3.13/site-packages/hooks/pytest_plugin.py",
                        r#"
                        def pytest_fixture_setup(fixturedef, request):
                            return None
                        "#,
                    ),
                    (
                        "/.venv/lib/python3.13/site-packages/plugins-1.0.dist-info/entry_points.txt",
                        entry_point,
                    ),
                    ("/src/pytest.ini", "[pytest]\nasyncio_mode = strict\n"),
                    ("/src/test_example.py", "def test_use(): ..."),
                ],
            );
            assert_eq!(
                awaited_fixtures(&test),
                AwaitedFixtures::Known {
                    always: AwaitedKinds::Declared,
                    sometimes: AwaitedKinds::Declared,
                },
                "{entry_point}"
            );
        }
    }

    /// the names pytest may check a `parametrize` mark of `name`, a test of `test`'s main file,
    /// against, sorted, or `None` when they cannot be bounded
    fn fixture_closure_of(test: &PytestTestCase, name: &str) -> Option<Vec<String>> {
        let definition = test.function_definition(test.path, name);
        let function = infer_definition_types(&test.db, definition).function_type(definition)?;
        let mut names: Vec<String> = fixture_closure(&test.db, function)?
            .iter()
            .map(ToString::to_string)
            .collect();
        names.sort();
        Some(names)
    }

    /// basedpython: pytest checks a test's `parametrize` marks against the names it asks the
    /// fixtures for, those its autouse fixtures and `usefixtures` marks give, those a hook adds,
    /// and those the fixtures of all these ask for in turn
    #[test]
    fn fixture_closure_takes_in_what_the_fixtures_of_a_test_ask_for() {
        // pytest's own plugins are left out, whose stubs here import the fixture decorator in a way
        // the model does not read
        let test = PytestTestCase::with_config(
            "/src/test_example.py",
            &[
                (
                    "/src/conftest.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def needs_a(a): ...

                    @pytest.fixture(autouse=True)
                    def automatic(automatic_dependency): ...

                    def pytest_generate_tests(metafunc):
                        metafunc.fixturenames.append("appended")
                    "#,
                ),
                (
                    "/src/test_example.py",
                    r#"
                    import pytest

                    @pytest.fixture
                    def local(local_dependency): ...

                    @pytest.mark.usefixtures("used")
                    def test_use(local, needs_a): ...
                    "#,
                ),
            ],
            "default_plugins = ()\nbuiltin_plugins = {*default_plugins}\n",
        );
        assert_eq!(
            fixture_closure_of(&test, "test_use"),
            Some(
                [
                    "a",
                    "appended",
                    "automatic",
                    "automatic_dependency",
                    "local",
                    "local_dependency",
                    "needs_a",
                    "used",
                ]
                .map(String::from)
                .to_vec()
            )
        );
    }

    /// basedpython: a binding that may hold an autouse fixture, or a hook that adds a name it does
    /// not spell, leaves the names a test uses unbounded
    #[test]
    fn fixture_closure_is_unknown_when_something_unread_may_add_to_it() {
        for conftest in [
            r#"
            import json

            automatic = json.loads("{}")
            "#,
            r#"
            def pytest_generate_tests(metafunc):
                metafunc.fixturenames.append(compute())
            "#,
            r#"
            def pytest_generate_tests(metafunc):
                names = metafunc.fixturenames
                names.append("appended")
            "#,
            r#"
            import pytest

            @pytest.fixture(autouse=AUTOUSE)
            def automatic(): ...
            "#,
        ] {
            let test = PytestTestCase::with_files(
                "/src/test_example.py",
                &[
                    ("/src/conftest.py", conftest),
                    ("/src/test_example.py", "def test_use(): ..."),
                ],
            );
            assert_eq!(fixture_closure_of(&test, "test_use"), None, "{conftest}");
        }
    }

    /// asserts that, in every module and class scope of `path`, the narrowed lookups answer as the
    /// full scans do, for every name a scope binds, every name a full scan exposes, and `probes`.
    /// returns, sorted, the names the module scope's lookup finds and the names a scope may bind
    /// to a fixture it does not recognise
    fn assert_narrowed_lookups_match(
        db: &TestDb,
        path: &str,
        probes: &[&str],
    ) -> (Vec<String>, Vec<String>) {
        let file = db.program_file(system_path_to_file(db, path).expect("the file exists"));
        let scopes: Vec<_> = semantic_index(db, file)
            .scope_ids()
            .filter(|scope| {
                let kind = scope.node(db).scope_kind();
                kind.is_module() || kind == ScopeKind::Class
            })
            .collect();
        let mut names: Vec<Name> = probes.iter().map(|probe| Name::new(*probe)).collect();
        for scope in &scopes {
            names.extend(
                place_table(db, *scope)
                    .symbols()
                    .map(|symbol| symbol.name().clone()),
            );
            names.extend(
                super::exposed_names(db, super::FixtureSearchScope::Scope(*scope)).cloned(),
            );
            names.extend(unread_fixtures(db, *scope).names.iter().cloned());
        }
        names.sort_unstable();
        names.dedup();

        let module_scope = global_scope(db, file);
        let mut found = Vec::new();
        let mut unread_found = Vec::new();
        for name in names {
            let narrowed = super::module_fixture_candidates(db, module_scope, name.clone());
            let every: Vec<_> = super::fixture_name_candidates(db, module_scope)
                .iter()
                .filter_map(|candidate| super::candidate_named(db, candidate, &name))
                .collect();
            assert_eq!(narrowed, &*every, "the fixtures of `{path}` named `{name}`");
            if !narrowed.is_empty() {
                found.push(name.to_string());
            }

            let mut binds_anywhere = false;
            for scope in &scopes {
                let unread = unread_fixtures(db, *scope);
                let binds = super::scope_binds_unread_fixture(db, *scope, name.clone());
                assert_eq!(
                    binds,
                    unread.names.contains(&name)
                        || unread.patterns.iter().any(|pattern| pattern.matches(&name)),
                    "an unread fixture of `{path}` named `{name}`"
                );
                binds_anywhere |= binds;
            }
            if binds_anywhere {
                unread_found.push(name.to_string());
            }
        }
        (found, unread_found)
    }

    /// basedpython: a lookup reads only the bindings whose syntax may give the name it looks up,
    /// and finds exactly what reading every binding of the scope finds: fixtures renamed by a
    /// literal or a computed `name`, through imports, re-exports, star imports and aliases, and
    /// bindings it does not recognise, whose fixtures an f-string may name by a pattern
    #[test]
    fn a_lookup_finds_what_every_binding_of_the_scope_gives() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/fixtures.py",
                    r#"
                    import pytest

                    NAME = "computed"

                    @pytest.fixture(name="imported")
                    def make_imported(): ...

                    @pytest.fixture(name="chained")
                    def make_chained(): ...

                    @pytest.fixture(name=NAME)
                    def computed_elsewhere(): ...

                    @pytest.fixture
                    def plain_fixture(): ...
                    "#,
                ),
                (
                    "/src/reexport.py",
                    "from fixtures import make_chained as again",
                ),
                (
                    "/src/starred.py",
                    r#"
                    import pytest

                    @pytest.fixture(name="starred")
                    def make_starred(): ...

                    @pytest.fixture
                    def star_plain(): ...
                    "#,
                ),
                (
                    "/src/deep.py",
                    r#"
                    import pytest

                    @pytest.fixture(name="through_star")
                    def make_deep(): ...
                    "#,
                ),
                ("/src/restarred.py", "from deep import *"),
                (
                    "/src/plugin.py",
                    r#"
                    from typing import TYPE_CHECKING
                    import pytest
                    from fixtures import make_imported as imported_here
                    from fixtures import computed_elsewhere, plain_fixture
                    from reexport import again
                    from starred import *
                    from restarred import make_deep

                    NAME = "computed_here"

                    @pytest.fixture(name=NAME)
                    def make_computed(): ...

                    @pytest.fixture(name=f"spelled")
                    def make_spelled(): ...

                    @pytest.fixture(name=f"_{NAME.upper()}_runner")
                    def make_patterned(): ...

                    @pytest.fixture(name="literal")
                    def make_literal(): ...

                    zz_alias = make_literal

                    def plain(): ...

                    if TYPE_CHECKING:
                        pass
                    else:
                        @pytest.fixture(name="old_name")
                        def old_implementation(): ...

                        legacy = plain()

                    value = plain()

                    class Holder:
                        @pytest.fixture(name=f"_{NAME.lower()}_method")
                        def make_method(self): ...

                        held = plain()
                    "#,
                ),
                ("/src/conftest.py", r#"pytest_plugins = ["plugin"]"#),
                ("/src/test_example.py", "def test_use(): ..."),
            ],
        );
        let (found, unread) = assert_narrowed_lookups_match(
            &test.db,
            "/src/plugin.py",
            &[
                "_COMPUTED_HERE_runner",
                "_computed_here_method",
                "_x_runner",
                "nosuch",
            ],
        );
        assert_eq!(
            found,
            [
                "chained",
                "computed",
                "computed_here",
                "imported",
                "literal",
                "plain_fixture",
                "spelled",
                "star_plain",
                "starred",
                "through_star",
            ]
        );
        assert_eq!(
            unread,
            [
                "_COMPUTED_HERE_runner",
                "_computed_here_method",
                "_x_runner",
                "held",
                "value",
            ]
        );
    }

    /// basedpython: each shape of declaration, alias and binding pytest may register a fixture
    /// through is found by a lookup exactly as by reading every binding of the scope
    #[test]
    fn a_lookup_finds_what_every_shape_of_declaration_gives() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/helpers.py",
                    r#"
                    import pytest

                    @pytest.fixture(name="helper_named")
                    def make_helper(): ...

                    @pytest.fixture(name="tried_named")
                    def make_tried(): ...
                    "#,
                ),
                (
                    "/src/plugin.py",
                    r#"
                    import functools
                    import random
                    from typing import TYPE_CHECKING, Final
                    import pytest
                    from helpers import make_helper as helper_alias

                    try:
                        from helpers import make_tried
                    except ImportError:
                        make_tried = None

                    FINAL_NAME: Final = "final_named"

                    class Names:
                        ATTRIBUTE = "attribute_named"

                    def make(): ...

                    marked = pytest.fixture(name="marked_named")

                    @marked
                    def through_marker(): ...

                    renaming = functools.partial(pytest.fixture, name="partial_named")

                    @renaming
                    def through_partial(): ...

                    @pytest.fixture(**{"name": "kwargs_named"})
                    def through_kwargs(): ...

                    def factory(name):
                        return pytest.fixture(name=name)

                    @factory("factory_named")
                    def through_factory(): ...

                    @pytest.fixture(name=FINAL_NAME)
                    def through_final(): ...

                    @pytest.fixture(name=Names.ATTRIBUTE)
                    def through_attribute(): ...

                    @pytest.fixture(name="yes" if TYPE_CHECKING else "no")
                    def through_condition(): ...

                    @pytest.fixture(name="con" "cat")
                    def through_concatenation(): ...

                    @pytest.fixture(name="plus" + "sum")
                    def through_sum(): ...

                    applied = pytest.fixture(name="applied_named")(make)
                    called = pytest.fixture(make, name="called_named")
                    annotated: object = pytest.fixture(name="annotated_named")(make)

                    if walrus := pytest.fixture(name="walrus_named")(make):
                        pass

                    for looped in [pytest.fixture(name="loop_named")(make)]:
                        pass

                    def other_decorator(function):
                        return function

                    @other_decorator
                    @pytest.fixture(name="below_named")
                    def decorated_below(): ...

                    @pytest.fixture(name="above_named")
                    @other_decorator
                    def decorated_above(): ...

                    @pytest.fixture(name="deleted_named")
                    def deleted(): ...

                    del deleted

                    @pytest.fixture(name="first_binding")
                    def rebound(): ...

                    @pytest.fixture(name="second_binding")
                    def rebound(): ...

                    if random.random():
                        @pytest.fixture(name="one_branch")
                        def branched(): ...
                    else:
                        @pytest.fixture(name="other_branch")
                        def branched(): ...

                    globals()["written"] = pytest.fixture(make)
                    globals()["written_as"] = pytest.fixture(make, name="written_named")

                    if not TYPE_CHECKING:
                        @pytest.fixture(name=FINAL_NAME + "_at_runtime")
                        def computed_at_runtime(): ...

                        @pytest.fixture(name="literal_at_runtime")
                        def make_literal_at_runtime(): ...

                        @pytest.fixture(name=f"spelled_at_runtime")
                        def make_spelled_at_runtime(): ...

                    class Holder:
                        @staticmethod
                        @pytest.fixture(name="static_named")
                        def static(): ...

                        if not TYPE_CHECKING:
                            @pytest.fixture(name="class_runtime_named")
                            def class_runtime(self): ...
                    "#,
                ),
                ("/src/test_example.py", "def test_use(): ..."),
            ],
        );
        let (found, unread) = assert_narrowed_lookups_match(
            &test.db,
            "/src/plugin.py",
            &[
                "final_named_at_runtime",
                "yes",
                "no",
                "concat",
                "plussum",
                "nosuch",
            ],
        );
        assert_eq!(
            found,
            [
                "above_named",
                "applied_named",
                "called_named",
                "concat",
                "final_named",
                "helper_named",
                "one_branch",
                "other_branch",
                "plussum",
                "second_binding",
                "through_kwargs",
                "tried_named",
                "yes"
            ]
        );
        assert_eq!(
            unread,
            [
                "annotated",
                "class_runtime_named",
                "decorated_below",
                "literal_at_runtime",
                "looped",
                "marked",
                "renaming",
                "spelled_at_runtime",
                "through_factory",
                "through_marker",
                "through_partial",
                "walrus",
                "written",
                "written_named",
            ]
        );
    }

    /// basedpython: an import of a stub is read as an import of its runtime module, whose
    /// decorator gives the fixture its name
    #[test]
    fn a_lookup_reads_the_runtime_module_of_an_imported_stub() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                ("/src/helpers.pyi", "def make_resource() -> int: ..."),
                (
                    "/src/helpers.py",
                    r#"
                    import pytest

                    @pytest.fixture(name="from_runtime")
                    def make_resource() -> int:
                        return 1
                    "#,
                ),
                ("/src/plugin.py", "from helpers import make_resource"),
                ("/src/test_example.py", "def test_use(): ..."),
            ],
        );
        let (found, unread) =
            assert_narrowed_lookups_match(&test.db, "/src/plugin.py", &["nosuch"]);
        assert_eq!(found, ["from_runtime"]);
        assert_eq!(unread, Vec::<String>::new());
    }

    /// basedpython: modules that star-import each other, and aliases of each other, give their
    /// fixtures the names their declarations do
    #[test]
    fn a_lookup_follows_imports_that_meet_in_a_cycle() {
        let test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/first.py",
                    r#"
                    from second import *
                    import pytest

                    @pytest.fixture(name="from_first")
                    def make_first(): ...

                    first_alias = second_alias
                    "#,
                ),
                (
                    "/src/second.py",
                    r#"
                    from first import *
                    import pytest

                    @pytest.fixture(name="from_second")
                    def make_second(): ...

                    second_alias = first_alias
                    "#,
                ),
                ("/src/test_example.py", "def test_use(): ..."),
            ],
        );
        let (found, unread) = assert_narrowed_lookups_match(&test.db, "/src/first.py", &["nosuch"]);
        assert_eq!(found, ["from_first", "from_second"]);
        assert_eq!(unread, ["first_alias", "second_alias"]);
    }

    /// basedpython: the names a plugin's bindings give are read again when the plugin changes
    #[test]
    fn a_lookup_follows_an_edit_of_the_name_a_plugin_gives() {
        let mut test = PytestTestCase::with_files(
            "/src/test_example.py",
            &[
                (
                    "/src/plugin.py",
                    r#"
                    import pytest

                    @pytest.fixture(name="first")
                    def make(): ...
                    "#,
                ),
                ("/src/test_example.py", "def test_use(): ..."),
            ],
        );
        let probes = ["first", "second", "third"];
        let (found, _) = assert_narrowed_lookups_match(&test.db, "/src/plugin.py", &probes);
        assert_eq!(found, ["first"]);

        test.write_file(
            "/src/plugin.py",
            r#"
            import pytest

            NAME = "second"

            @pytest.fixture(name=NAME)
            def make(): ...
            "#,
        );
        let (found, _) = assert_narrowed_lookups_match(&test.db, "/src/plugin.py", &probes);
        assert_eq!(found, ["second"]);

        test.write_file(
            "/src/plugin.py",
            r#"
            import pytest

            @pytest.fixture(name="third")
            def make(): ...
            "#,
        );
        let (found, _) = assert_narrowed_lookups_match(&test.db, "/src/plugin.py", &probes);
        assert_eq!(found, ["third"]);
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

        fn write_file(&mut self, path: &'static str, source: &str) {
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
            semantic_index(&self.db, file).expect_single_definition(&self.db, function)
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

            FullRenderer::new(
                db,
                &DisplayDiagnosticConfig::new(ProgramIdentity::BASEDPYTHON).context(0),
            )
            .display(&[diagnostic])
            .to_string()
            .replace('\\', "/")
        }

        fn parameter_type(&self, name: &str) -> String {
            let db = &self.test.db;
            let parameter = self.parameter_definition(name);
            let env = ProgramEnvironment::from_definition(parameter);
            binding_type(db, parameter).display(db, &env).to_string()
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
            index.expect_single_definition(db, parameter)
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
    usefixtures: MarkDecorator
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
