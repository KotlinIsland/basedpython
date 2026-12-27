//! whether renaming a fixture keeps every request resolving to what it resolves to now
//!
//! renaming a fixture renames the requests that find it, each parameter and string that asks for
//! it, and nothing else. that keeps what pytest gives every request only when no request finds the
//! fixture through anything but the name being renamed, and none finds anything else through the
//! new name. it does not where the fixture takes part in an override, or the new name is taken:
//!
//! ```py
//! # conftest.py
//! @pytest.fixture
//! def backend(): ...
//!
//! @pytest.fixture
//! def database(): ...
//!
//! # test_query.py
//! @pytest.fixture
//! def backend(backend): ...  # overrides the conftest's `backend` for this module
//!
//! def test_query(backend): ...
//! ```
//!
//! renaming the conftest's `backend` leaves the module's asking for a fixture that is gone, and
//! renaming either to `database` has the requests of `database` find it. pytest also asks for a
//! fixture by name where an autouse fixture serves a test, and that request is in no test's text,
//! so a fixture that takes part in an override is never renamed, whichever side of it it is on
//!
//! a request whose name is not written as a string the rename can reach, or that the checker
//! cannot tie to the tests or the fixture it asks on behalf of, may ask for either name, and keeps
//! the fixture from being renamed (see [`unread_fixture_request_conflict`]):
//!
//! ```py
//! def load(request: pytest.FixtureRequest):
//!     return request.getfixturevalue("backend")  # for whichever test calls it
//!
//! def test_query(request):
//!     request.getfixturevalue(NAME)
//! ```
//!
//! a requesting parameter is renamed with its uses, so a function that asks for the fixture must
//! not have the new name already, whether as another parameter, `def test(backend, database=1)`, or
//! as a name its body or a scope within it binds or reads

use ruff_db::files::FileRange;
use ruff_db::parsed::parsed_module;
use ruff_db::source::source_text;
use ruff_python_ast::name::Name;
use ruff_python_ast::statement_visitor::StatementVisitor;
use ruff_text_size::Ranged;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::scope::{FileScopeId, NodeWithScopeRef};
use ty_python_core::{ProgramFile, SemanticIndex, place_table, semantic_index};

use super::arguments::fixture_argument_names;
use super::fixtures::Overrider;
use super::literal_requests::{FunctionCollector, fixture_strings, unread_fixture_requests};
use super::nodes::nodes_seeing;
use super::plugins::session_plugins;
use super::{
    FixtureLookup, fixtures, is_fixture_request, is_test_file, listed_parametrize_names,
    lookup_fixture, lookup_in_scopes, parametrized_names, registered_position, searched_conftests,
};
use super::{RoleReading, collected_role};
use crate::Db;
use crate::types::dedicated::role::FunctionFrameworkRole;
use crate::types::{FunctionType, ProgramEnvironment, infer_definition_types};

/// why renaming a fixture would change what a request resolves to
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixtureRenameConflict<'db> {
    /// the fixture overrides this one of its name, which a test it serves would find in its place
    Overrides(Definition<'db>),
    /// the fixture asks for its own name, which is a request of the fixture it overrides
    RequestsItself,
    /// this fixture of the same name overrides it for some of the tests that see it
    OverriddenBy(Definition<'db>),
    /// a test that sees the fixture already finds this fixture by the new name, or pytest's
    /// `request` when there is none
    Taken(Option<Definition<'db>>),
    /// this request of the new name would find the fixture once it is renamed
    Captures(FileRange),
    /// a class body reads the fixture here as the module's name, where the class binds a name
    /// spelled alike
    ReadByClassBindingName(FileRange),
    /// this request finds the fixture and another one, for different tests
    Shared(FileRange),
    /// a `parametrize` mark of the test making this request passes the name to the fixture with
    /// `indirect`, or may
    PassedIndirectly(FileRange),
    /// this string names the fixture with escapes, whose text is not the name
    Escaped(FileRange),
    /// what pytest gives this request, or a request of the fixture, cannot be told
    Undetermined(Option<FileRange>),
    /// this request asks for a name the checker does not read: `name` when it reads which of the
    /// two names it may be, `written` when it is written as a string of one part, whose tests or
    /// fixture are not known
    Unread {
        request: FileRange,
        name: Option<Name>,
        written: bool,
    },
    /// a function that asks for the fixture, and whose parameter would be renamed, already has
    /// this parameter of the new name
    ParameterTaken(FileRange),
    /// a function that asks for the fixture by this parameter, which would be renamed, already
    /// binds or reads the new name, in its body or a scope within it
    NameTaken(FileRange),
}

/// what pytest gives a parameter of a test or a fixture, which a rename of the parameter would
/// change the request of
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParameterRequest<'db> {
    /// this fixture, and no other
    Fixture(Definition<'db>),
    /// one of several fixtures, for different tests
    Fixtures,
    /// pytest's own `request`
    Request,
    /// nothing: no fixture is named so
    Missing,
    /// what it is given cannot be told
    Undetermined,
}

/// what pytest gives the parameter `parameter` declares, or `None` when pytest does not ask the
/// fixtures for it
pub fn parameter_request<'db>(
    db: &'db dyn Db,
    parameter: Definition<'db>,
) -> Option<ParameterRequest<'db>> {
    read_parameter_request(db, parameter, RoleReading::Collected)
}

/// [`parameter_request`], of a test or a fixture whose role, and the lookup of whose request, is
/// read as `roles` reads it
pub(super) fn read_parameter_request<'db>(
    db: &'db dyn Db,
    parameter: Definition<'db>,
    roles: RoleReading,
) -> Option<ParameterRequest<'db>> {
    let name = parameter.place(db).as_symbol().map(|symbol| {
        place_table(db, parameter.scope(db))
            .symbol(symbol)
            .name()
            .clone()
    })?;
    let function = parameter_function(db, parameter, roles)?;
    if roles.argument_names(db, function).is_none() {
        return Some(ParameterRequest::Undetermined);
    }
    if !roles.is_fixture_request(db, function, &name) {
        return None;
    }
    Some(match roles.lookup(db, function, &name) {
        FixtureLookup::Found(found) => match &**found {
            [(fixture, _)] => ParameterRequest::Fixture(*fixture),
            _ => ParameterRequest::Fixtures,
        },
        FixtureLookup::Request => ParameterRequest::Request,
        FixtureLookup::Missing => ParameterRequest::Missing,
        FixtureLookup::Undetermined(_) => ParameterRequest::Undetermined,
    })
}

/// the test or the fixture the parameter `parameter` declares is a parameter of, its role read as
/// `roles` reads it
pub(super) fn parameter_function<'db>(
    db: &'db dyn Db,
    parameter: Definition<'db>,
    roles: RoleReading,
) -> Option<FunctionType<'db>> {
    let DefinitionKind::Parameter(_) = parameter.kind(db) else {
        return None;
    };
    let index = semantic_index(db, parameter.program_file(db));
    let function = index.scope(parameter.file_scope(db)).node().as_function()?;
    let definition = index.expect_single_definition(db, function);
    let function = infer_definition_types(db, definition).function_type(definition)?;
    roles
        .role(db, function)
        .is_some_and(FunctionFrameworkRole::is_pytest)
        .then_some(function)
}

/// what keeps renaming the fixture `fixture` declares from `old` to `new` from leaving every
/// request resolving as it does, as far as the fixture itself and the tests that see it say. the
/// requests of each module are [`fixture_rename_conflict_in_file`]'s
///
/// without `new`, only what keeps the fixture from being renamed to any name is said
pub fn fixture_rename_conflict<'db>(
    db: &'db dyn Db,
    fixture: Definition<'db>,
    old: &Name,
    new: Option<&Name>,
) -> Option<FixtureRenameConflict<'db>> {
    let Some(function) = fixture_function(db, fixture) else {
        return Some(FixtureRenameConflict::Undetermined(None));
    };
    match fixture_argument_names(db, function) {
        Some(requested) if requested.contains(old) => {
            return Some(FixtureRenameConflict::RequestsItself);
        }
        Some(_) => {}
        None => return Some(FixtureRenameConflict::Undetermined(None)),
    }
    let nodes = nodes_seeing(db, fixture);
    let places: Vec<(ProgramFile<'db>, Vec<Definition<'db>>)> = if nodes.is_empty() {
        vec![(
            fixture.program_file(db),
            fixtures::enclosing_classes(db, fixture).collect(),
        )]
    } else {
        // a module that is neither a test module nor a conftest serves the tests of the sessions
        // that register it as a plugin
        let file = fixture.program_file(db);
        let is_plugin = !is_test_file(db, file);
        let mut places = Vec::with_capacity(nodes.len());
        for node in nodes {
            if is_plugin
                && !session_plugins(db, node.module)
                    .iter()
                    .any(|session| session.files(db).any(|plugin| plugin == file))
            {
                continue;
            }
            // a class that is not seen may give the tests any fixture
            if node.open {
                return Some(FixtureRenameConflict::Undetermined(None));
            }
            places.push((node.module, node.classes.into_vec()));
        }
        places
    };
    for (module, classes) in places {
        if let Some(conflict) = conflict_at(db, fixture, module, &classes, old, new) {
            return Some(conflict);
        }
    }
    None
}

/// what keeps the fixture from being renamed, as the tests collected from `module` under `classes`
/// see it: another fixture of its name they find in its place, or would find were it gone, and a
/// fixture they find by the new name
fn conflict_at<'db>(
    db: &'db dyn Db,
    fixture: Definition<'db>,
    module: ProgramFile<'db>,
    classes: &[Definition<'db>],
    old: &Name,
    new: Option<&Name>,
) -> Option<FixtureRenameConflict<'db>> {
    let env = ProgramEnvironment::from_file(module);
    let modules: Vec<(ProgramFile<'db>, bool)> = std::iter::once((module, true))
        .chain(searched_conftests(db, module).iter().copied())
        .collect();
    let lookup = |start: usize, overrider: Option<Overrider<'db>>, name: &Name| {
        lookup_in_scopes(
            db, &env, module, classes, &modules, start, overrider, name, None,
        )
    };

    match lookup(0, None, old) {
        FixtureLookup::Found(found) => {
            if let Some((other, _)) = found.iter().find(|(found, _)| *found != fixture) {
                return Some(FixtureRenameConflict::OverriddenBy(*other));
            }
        }
        FixtureLookup::Request | FixtureLookup::Undetermined(_) | FixtureLookup::Missing => {
            return Some(FixtureRenameConflict::Undetermined(None));
        }
    }
    // the fixture these tests would find were it gone is the one it overrides, which a request of
    // its own name asks for. a plugin's is found after every class and module
    let position = match registered_position(db, classes, &modules, old, fixture) {
        Some(position) => position,
        None if !is_test_file(db, fixture.program_file(db)) => classes.len() + modules.len(),
        None => return Some(FixtureRenameConflict::Undetermined(None)),
    };
    match lookup(position, Some(Overrider::Nearest(fixture)), old) {
        FixtureLookup::Found(found) => {
            return Some(match found.first() {
                Some((other, _)) => FixtureRenameConflict::Overrides(*other),
                None => FixtureRenameConflict::Undetermined(None),
            });
        }
        FixtureLookup::Undetermined(_) => return Some(FixtureRenameConflict::Undetermined(None)),
        FixtureLookup::Request | FixtureLookup::Missing => {}
    }
    match new.map(|new| lookup(0, None, new)) {
        Some(FixtureLookup::Found(found)) => Some(match found.first() {
            Some((other, _)) => FixtureRenameConflict::Taken(Some(*other)),
            None => FixtureRenameConflict::Undetermined(None),
        }),
        Some(FixtureLookup::Request) => Some(FixtureRenameConflict::Taken(None)),
        Some(FixtureLookup::Undetermined(_)) => Some(FixtureRenameConflict::Undetermined(None)),
        Some(FixtureLookup::Missing) | None => None,
    }
}

/// what keeps renaming the fixture `fixture` declares from `old` to `new` from leaving the requests
/// `file` makes resolving as they do: a request of `old` that finds it and another fixture, or whose
/// fixture cannot be told, and a request of `new` from where the fixture is seen
pub fn fixture_rename_conflict_in_file<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    fixture: Definition<'db>,
    old: &Name,
    new: &Name,
) -> Option<FixtureRenameConflict<'db>> {
    if let Some(read) = fixtures::class_alias_of_module_name(db, file, fixture, old) {
        return Some(FixtureRenameConflict::ReadByClassBindingName(read));
    }
    let module = parsed_module(db, file.python_file(db)).load(db);
    let index = semantic_index(db, file);
    let mut functions = FunctionCollector::default();
    functions.visit_body(module.suite());
    for node in functions.functions {
        let parameter_named = |name: &Name| {
            node.parameters
                .iter()
                .find(|parameter| parameter.name().id == *name)
                .map(|parameter| FileRange::new(file.file(db), parameter.name().range()))
        };
        let Some(first) = parameter_named(old).or_else(|| parameter_named(new)) else {
            continue;
        };
        let definition = index.expect_single_definition(db, node);
        let Some(function) = infer_definition_types(db, definition).function_type(definition)
        else {
            continue;
        };
        if !collected_role(db, function).is_some_and(FunctionFrameworkRole::is_pytest) {
            continue;
        }
        let Some(requested) = fixture_argument_names(db, function) else {
            return Some(FixtureRenameConflict::Undetermined(Some(first)));
        };
        for name in [old, new] {
            let Some(range) = parameter_named(name) else {
                continue;
            };
            if !requested.contains(name) || !is_fixture_request(db, function, name) {
                continue;
            }
            let lookup = |name: &Name| lookup_fixture(db, function, name).clone();
            if let Some(conflict) = request_conflict(fixture, old, name == new, &lookup, range) {
                return Some(conflict);
            }
            if name != old || !finds(&lookup(old), fixture) {
                continue;
            }
            // a name a `parametrize` mark lists that pytest asks the fixtures for is one it passes
            // to the fixture, in a string that is not renamed
            if listed_parametrize_names(db, function).may_pass(old) {
                return Some(FixtureRenameConflict::PassedIndirectly(range));
            }
            // the parameter is renamed with its uses, which the new name would then be
            if let Some(taken) = parameter_named(new) {
                return Some(FixtureRenameConflict::ParameterTaken(taken));
            }
            let scope = index.node_scope(NodeWithScopeRef::Function(node));
            if names_within(index, scope, new) {
                return Some(FixtureRenameConflict::NameTaken(range));
            }
        }
    }

    let source = source_text(db, file.file(db));
    for (range, string) in fixture_strings(db, file) {
        if string.name != *old && string.name != *new {
            continue;
        }
        // a string written with escapes is renamed only by its text, which is not the name
        let escaped = &source[range] != string.name.as_str();
        let range = FileRange::new(file.file(db), range);
        for requester in &string.requesters {
            if parametrized_names(db, requester.function()).may_pass(&string.name) {
                continue;
            }
            if escaped && (string.name == *new || finds(&requester.lookup(db, old), fixture)) {
                return Some(FixtureRenameConflict::Escaped(range));
            }
            if let Some(conflict) = request_conflict(
                fixture,
                old,
                string.name == *new,
                &|name| requester.lookup(db, name),
                range,
            ) {
                return Some(conflict);
            }
        }
    }
    None
}

/// what keeps renaming a fixture from `old` to `new` from leaving the requests by name `file` makes
/// that the checker does not read resolving as they do: one that may ask for either name (see
/// `unread_fixture_requests`), or a string that names either with escapes, whose text spells
/// neither
pub fn unread_fixture_request_conflict<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    old: &Name,
    new: &Name,
) -> Option<FixtureRenameConflict<'db>> {
    let source = source_text(db, file.file(db));
    if let Some((range, _)) = fixture_strings(db, file)
        .into_iter()
        .find(|(range, string)| {
            (string.name == *old || string.name == *new) && &source[*range] != string.name.as_str()
        })
    {
        return Some(FixtureRenameConflict::Escaped(FileRange::new(
            file.file(db),
            range,
        )));
    }
    unread_fixture_requests(db, file)
        .iter()
        .find_map(|request| {
            let name = match &request.names {
                None => None,
                Some(names) => Some(
                    [old, new]
                        .into_iter()
                        .find(|name| names.contains(name))?
                        .clone(),
                ),
            };
            Some(FixtureRenameConflict::Unread {
                request: FileRange::new(file.file(db), request.range),
                name,
                written: request.written,
            })
        })
}

/// whether `scope`, or a scope within it, binds or reads `name`
fn names_within(index: &SemanticIndex<'_>, scope: FileScopeId, name: &Name) -> bool {
    index.place_table(scope).symbol_id(name).is_some()
        || index
            .child_scopes(scope)
            .any(|(child, _)| names_within(index, child, name))
}

/// what keeps one request, at `range`, from resolving as it does once the fixture is renamed.
/// `lookup` finds what the requester is given for a name, and `of_new` says the request is of the
/// new name rather than of `old`
fn request_conflict<'db>(
    fixture: Definition<'db>,
    old: &Name,
    of_new: bool,
    lookup: &dyn Fn(&Name) -> FixtureLookup<'db>,
    range: FileRange,
) -> Option<FixtureRenameConflict<'db>> {
    // a requester finds the fixture by its old name exactly where it sees it, as the fixture is
    // overridden nowhere it is seen
    let found = lookup(old);
    match &found {
        FixtureLookup::Found(all) if finds(&found, fixture) => {
            if of_new {
                Some(FixtureRenameConflict::Captures(range))
            } else if all.len() > 1 {
                Some(FixtureRenameConflict::Shared(range))
            } else {
                None
            }
        }
        FixtureLookup::Found(_) | FixtureLookup::Request | FixtureLookup::Missing => None,
        // a request of the fixture that may be given something else besides stays as it is, and
        // one of the new name may come to find it
        FixtureLookup::Undetermined(_) => Some(FixtureRenameConflict::Undetermined(Some(range))),
    }
}

/// the function the fixture `fixture` declares with a `def`
fn fixture_function<'db>(db: &'db dyn Db, fixture: Definition<'db>) -> Option<FunctionType<'db>> {
    if !matches!(fixture.kind(db), DefinitionKind::Function(_)) {
        return None;
    }
    infer_definition_types(db, fixture).function_type(fixture)
}

/// whether `lookup` finds `fixture`, among others or alone
fn finds<'db>(lookup: &FixtureLookup<'db>, fixture: Definition<'db>) -> bool {
    matches!(lookup, FixtureLookup::Found(found) if found.iter().any(|(found, _)| *found == fixture))
}
