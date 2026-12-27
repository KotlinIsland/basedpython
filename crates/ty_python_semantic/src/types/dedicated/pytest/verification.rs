//! what pytest passes each function it calls for an item, replayed as pytest resolves it
//!
//! a test's or a fixture's body is typed with what its home gives it (see [`super::home_lookup`]),
//! but pytest runs the test wherever it collects it, an *item*: a test under a node (see
//! [`super::nodes`]). there the test's requests, and the requests of every fixture pytest sets up
//! for it, may resolve to other fixtures, which may provide other types:
//!
//! ```py
//! class TestBase:
//!     @pytest.fixture
//!     def impl(self) -> int: ...
//!
//!     def test_impl(self, impl): ...  # typed with `int`
//!
//! class TestStr(TestBase):
//!     @pytest.fixture
//!     def impl(self) -> str: ...      # `TestStr::test_impl` is passed a `str`
//! ```
//!
//! so the check pass replays each item as pytest sets it up, and checks what each *value site*, a
//! parameter pytest fills of the test or of a fixture it sets up, is passed against the type the
//! body was typed with. pytest computes the names the item uses (`getfixtureclosure`): those of
//! its autouse fixtures, its `usefixtures` marks and the configuration's `usefixtures` option, and
//! the test's own, then each name the fixture found for one of them asks for in turn. it requests
//! them in that order, sorted by scope, widest first (`_fillfixtures`), and each fixture it sets up
//! requests its own names as it is set up. a request takes, in turn:
//!
//! 1. the values a `parametrize` mark of the item passes the name directly: pytest gives the name
//!    a fixture of its own in place of every other, so every function of the item that asks for it
//!    is passed those values
//! 2. the fixture of the name already set up for the item, where there is one: pytest caches the
//!    last one it finished by name (`FixtureRequest._fixture_defs`)
//! 3. the fixture of the name pytest's lookup finds from the item's node, one level further out
//!    for each fixture of the name still being set up (`_get_active_fixturedef`), so an override
//!    asking for its own name is given the fixture it overrides
//!
//! a binding of a dynamic value nearer than the fixture found, as `json.loads` gives, or
//! `pytest.importorskip` of a module that doesn't resolve, may hold a fixture of the name, which
//! passes a value of a dynamic type: the request takes that beside what the fixtures behind the
//! binding provide (see [`super::replayed_lookup`])
//!
//! where something the replay does not read may request a fixture, such as a `usefixtures` mark
//! it cannot read or a `request` that escapes the functions that are read, the item is *open*: the
//! fixtures may be set up in another order, so a fixture's request may also take what any level
//! of the name gives it that it may be asked for under (see [`levels_reaching`])
//!
//! each fixture set up for the item is passed the parameter the item's case holds for the name it
//! is set up under as its `request.param`, which is a value site too (see [`Replay::param`])
//!
//! an item whose collection pytest fails runs none of its cases, so nothing is passed there: a
//! `parametrize` mark pytest refuses fails the collector of its test, the module or the innermost
//! class, and with it every other test collected there (see [`super::failures::collection_fails`])
//!
//! pytest's own `pytest_pyfunc_call` calls the test with the values it set up. an implementation
//! of a `conftest.py` or a plugin that is not a wrapper calls it in pytest's place, with whatever
//! arguments it gives it, so the test's own value sites are undetermined there, while the fixtures
//! are still set up as pytest sets them up
//!
//! nothing here is reached from the inference of a body, which reads only the home

use ruff_python_ast::name::Name;
use rustc_hash::{FxHashMap, FxHashSet};
use ty_python_core::ProgramFile;
use ty_python_core::definition::{Definition, DefinitionKind};

use super::abstractness::{Abstractness, definition_abstractness};
use super::arguments::{fixture_argument_names, is_patched};
use super::chains::{
    asked_names, is_registered_once, may_ask_for, may_ask_for_name, may_finish_for,
};
use super::closure::{
    ANYIO_BACKEND, added_fixture_names, fixture_requests, is_async, serving_scopes,
    usefixtures_names,
};
use super::failures::collection_fails;
use super::fixtures::{FixtureScope, autouse_fixtures, fixture_declaration};
use super::nodes::{CollectionNode, DirectNames, collecting_nodes, fixture_items};
use super::plugins::{
    ITEM_HOOK, PYFUNC_CALL_HOOK, PluginScope, SessionPlugins, implements_hook,
    implements_non_wrapper_hook, session_plugins,
};
use super::values::{
    DeclaredParams, DirectValues, PassedValue, declared_params, item_direct_values,
};
use super::{
    FixtureLookup, FixtureSource, ReplayedLookup, Requester, RoleReading, Unread, collected_role,
    has_unreadable_parametrize, inherited_class_patch, may_be_supplied_otherwise, replayed_lookup,
    replayed_override, searched_conftests,
};
use crate::types::dedicated::role::FunctionFrameworkRole;
use crate::types::generics::Specialization;
use crate::types::{FunctionType, ProgramEnvironment, infer_definition_types};
use crate::{Db, FxIndexMap, FxIndexSet};

/// a test pytest collects under a node
#[salsa::interned(debug, heap_size = ruff_memory_usage::heap_size)]
struct Item<'db> {
    #[returns(ref)]
    node: CollectionNode<'db>,
    #[returns(copy)]
    test: Definition<'db>,
}

/// what pytest passes a value site at an item
#[derive(Debug, Clone, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(super) enum SiteValue<'db> {
    /// what the fixtures pytest's resolution finds provide, each equally viable, beside a value of a
    /// dynamic type where a binding of one nearer than them may hold a fixture of the name (see
    /// [`super::replayed_lookup`])
    Fixtures {
        fixtures: Box<[SiteFixture<'db>]>,
        dynamic: Option<Definition<'db>>,
    },
    /// the values a `parametrize` mark of the item passes the name directly
    Direct(Box<[PassedValue<'db>]>),
    /// a source the checker cannot read may pass the name: the one named
    Undetermined(Unread<'db>),
    /// no fixture answers the name, so pytest passes nothing: it fails the item as it sets it up,
    /// unless it skips the item first
    Missing,
}

/// a fixture pytest's resolution finds for a value site, read one way: from its source, with the
/// specialization of its class that the class it is found through gives (see
/// [`super::fixtures::inherited_specialization`])
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct SiteFixture<'db> {
    pub(super) definition: Definition<'db>,
    pub(super) source: FixtureSource,
    pub(super) specialization: Option<Specialization<'db>>,
}

/// what pytest passes each value site of one item (see the module docs)
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct ItemTree<'db> {
    /// what each name the test asks for is passed
    test: Box<[(Name, SiteValue<'db>)]>,
    /// what each name a fixture pytest sets up for the item asks for is passed, by the fixture's
    /// definition
    fixtures: Box<[(Definition<'db>, Name, SiteValue<'db>)]>,
    /// what pytest passes each fixture it sets up for the item as its `request.param`, by the
    /// fixture's definition, with the name it sets it up under (see [`Replay::param`])
    params: Box<[(Definition<'db>, Name, SiteValue<'db>)]>,
    /// what `request.getfixturevalue` gives each name the test, or a fixture pytest sets up for
    /// the item, passes it as a string, by the function's definition. a name it asks for by a
    /// parameter too is given what the parameter is
    fixture_values: Box<[(Definition<'db>, Name, SiteValue<'db>)]>,
    /// the fixtures pytest sets up for the item that are abstract methods with a trivial body,
    /// with the name it sets each up under (see [`abstract_fixtures`])
    abstract_fixtures: Box<[(Definition<'db>, Name)]>,
    /// something the replay does not read may request fixtures, so they may be set up in another
    /// order, and fixtures it did not set up may be
    open: bool,
    /// a source the replay cannot read that may make the item otherwise, so that nothing it is
    /// passed is known: every value site of the item is undetermined
    given_up: Option<Unread<'db>>,
}

impl<'db> ItemTree<'db> {
    fn given_up(unread: Unread<'db>) -> Self {
        Self {
            open: true,
            given_up: Some(unread),
            ..Self::default()
        }
    }
}

/// what pytest passes the value site `name` of `function`, a test or a fixture, at each item it
/// may run it for, with the item's node and test
pub(super) fn site_values<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    name: &Name,
) -> Vec<(CollectionNode<'db>, Definition<'db>, SiteValue<'db>)> {
    let definition = function.definition(db);
    let mut values = Vec::new();
    match collected_role(db, function) {
        Some(FunctionFrameworkRole::PytestTest) => {
            for (node, _) in collecting_nodes(db, definition) {
                let tree = item_tree(db, Item::new(db, node.clone(), definition));
                if let Some(unread) = tree.given_up {
                    values.push((node.clone(), definition, SiteValue::Undetermined(unread)));
                    continue;
                }
                for (asked, value) in &tree.test {
                    if asked == name {
                        values.push((node.clone(), definition, value.clone()));
                    }
                }
            }
        }
        Some(FunctionFrameworkRole::PytestFixture) => {
            for (node, test, bounded) in fixture_items(db, definition) {
                let tree = item_tree(db, Item::new(db, node.clone(), test));
                // an item that is not read is passed what is not known wherever the fixture is set
                // up for it. where the fixtures its node's tests use are not bounded either, that
                // the fixture is set up for it at all is not known, which leaves nothing to verify
                if let Some(unread) = tree.given_up {
                    if bounded {
                        values.push((node.clone(), test, SiteValue::Undetermined(unread)));
                    }
                    continue;
                }
                let mut found = false;
                let mut from_fixtures = true;
                for (fixture, asked, value) in &tree.fixtures {
                    if *fixture == definition && asked == name {
                        found = true;
                        from_fixtures &= matches!(value, SiteValue::Fixtures { .. });
                        values.push((node.clone(), test, value.clone()));
                    }
                }
                // in an open item the fixture may be set up while fixtures the replay did not
                // follow are, so it may be passed what any level of the name it may be asked
                // for under gives. a name the item parametrizes directly is passed the mark's
                // values whenever it is asked for, whatever is being set up
                if found && from_fixtures && tree.open {
                    for value in levels_reaching(db, &node, definition, name) {
                        values.push((node.clone(), test, value.clone()));
                    }
                }
            }
        }
        Some(FunctionFrameworkRole::Composable) | None => {}
    }
    values
}

/// what pytest passes the fixture `function` as its `request.param` at each item it may set it up
/// for, with the item's node and test and the name it sets the fixture up under. an item that is
/// not read, where the fixtures its node's tests use are bounded, passes what is not known
///
/// the fixture's body is typed with the `params` of its name's chain at its home (see
/// [`super::values::home_request_params`]), while an item passes what its own `parametrize` marks
/// pass the name indirectly, or the `params` of the chain from the item's node:
///
/// ```py
/// # conftest.py
/// @pytest.fixture(params=["eu", "us"])
/// def region(request): ...  # `request.param` is typed `Literal["eu", "us"]`
///
/// # test_a.py
/// @pytest.mark.parametrize("region", ["high"], indirect=True)
/// def test_high(region): ...  # passes the conftest's `region` `"high"`
/// ```
pub(super) fn request_param_values<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
) -> Vec<(CollectionNode<'db>, Definition<'db>, Name, SiteValue<'db>)> {
    let definition = function.definition(db);
    let mut values = Vec::new();
    if collected_role(db, function) != Some(FunctionFrameworkRole::PytestFixture) {
        return values;
    }
    for (node, test, bounded) in fixture_items(db, definition) {
        let tree = item_tree(db, Item::new(db, node.clone(), test));
        if let Some(unread) = tree.given_up {
            if bounded {
                values.push((
                    node.clone(),
                    test,
                    function.name(db).clone(),
                    SiteValue::Undetermined(unread),
                ));
            }
            continue;
        }
        for (fixture, name, value) in &tree.params {
            if *fixture == definition {
                values.push((node.clone(), test, name.clone(), value.clone()));
            }
        }
    }
    values
}

/// what `request.getfixturevalue(name)` gives in `function`, a test or a fixture, at each item it
/// may run it for, with the item's node and test (`FixtureRequest._get_active_fixturedef`):
/// what the name is given at the moment the call is made, as a parameter of that name would be.
/// the test's calls are made once every fixture pytest sets up before it runs is set up, and a
/// fixture's as it is set up, while it is the innermost fixture being set up, so a call of its
/// own name gives the fixture it overrides
///
/// ```py
/// # conftest.py
/// @pytest.fixture
/// def db() -> str: ...
///
/// # test_a.py
/// @pytest.fixture
/// def db() -> int: ...
///
/// def test_db(request):
///     request.getfixturevalue("db")  # typed `int`, as `test_a.py` gives `db`
///
/// # sub/test_b.py
/// from test_a import test_db         # collected here too, where `db` gives a `str`
/// ```
pub(super) fn fixture_value_values<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    name: &Name,
) -> Vec<(CollectionNode<'db>, Definition<'db>, SiteValue<'db>)> {
    let definition = function.definition(db);
    let items: Vec<(CollectionNode<'db>, Definition<'db>, bool)> =
        match collected_role(db, function) {
            Some(FunctionFrameworkRole::PytestTest) => collecting_nodes(db, definition)
                .iter()
                .map(|(node, _)| (node.clone(), definition, true))
                .collect(),
            Some(FunctionFrameworkRole::PytestFixture) => fixture_items(db, definition),
            Some(FunctionFrameworkRole::Composable) | None => Vec::new(),
        };
    let mut values = Vec::new();
    for (node, test, bounded) in items {
        let tree = item_tree(db, Item::new(db, node.clone(), test));
        if let Some(unread) = tree.given_up {
            if bounded {
                values.push((node.clone(), test, SiteValue::Undetermined(unread)));
            }
            continue;
        }
        let mut found = false;
        let mut from_fixtures = true;
        for (asking, asked, value) in &tree.fixture_values {
            if *asking == definition && asked == name {
                found = true;
                from_fixtures &= matches!(value, SiteValue::Fixtures { .. });
                values.push((node.clone(), test, value.clone()));
            }
        }
        // a fixture of an open item may be set up while fixtures the replay did not follow are
        // (see `site_values`)
        if found && from_fixtures && tree.open && test != definition {
            for value in levels_reaching(db, &node, definition, name) {
                values.push((node.clone(), test, value.clone()));
            }
        }
    }
    values
}

/// the fixtures pytest calls for the test `test` at each item it runs it for that are abstract
/// methods with a trivial body, with the item's node and the name pytest sets each up under. a
/// fixture declared abstract provides the type its function is annotated with (see
/// [`super::abstractness`]), but pytest calls the function, whose trivial body gives back `None`.
/// pytest collects no class `inspect.isabstract` says is abstract, so this is a class that is not
/// an `abc.ABC`, or a fixture of a module:
///
/// ```py
/// class Base:
///     @pytest.fixture
///     @abc.abstractmethod
///     def db(self) -> Database: ...
///
/// class TestSub(Base):
///     def test_db(self, db): ...  # pytest passes `None`
/// ```
pub(super) fn abstract_fixtures<'db>(
    db: &'db dyn Db,
    test: Definition<'db>,
) -> Vec<(CollectionNode<'db>, Definition<'db>, Name)> {
    let mut found = Vec::new();
    for (node, _) in collecting_nodes(db, test) {
        let tree = item_tree(db, Item::new(db, node.clone(), test));
        for (fixture, name) in &tree.abstract_fixtures {
            found.push((node.clone(), *fixture, name.clone()));
        }
    }
    found
}

/// what a request of `name` that the fixture `fixture` makes may take at an item of `node` whose
/// fixtures may be set up in any order: the fixture the lookup finds from the node, and the one
/// further out than each fixture of the name that may ask for `fixture`, itself or through others,
/// while it is still being set up. a fixture of the name asks for the one it overrides, and a level
/// further out is set up only while every level before it is, each having asked for the name. a
/// level that cannot be set up while those before it and `fixture` are gives nothing (see
/// [`may_finish_for`])
fn levels_reaching<'db>(
    db: &'db dyn Db,
    node: &CollectionNode<'db>,
    fixture: Definition<'db>,
    name: &Name,
) -> &'db [SiteValue<'db>] {
    super::project::assert_outside_home("pytest::verification::levels_reaching");
    levels_reaching_query(db, LevelRequest::new(db, node, fixture, name))
}

/// a request of a name that a fixture makes at the items of a node
#[salsa::interned(debug, heap_size = ruff_memory_usage::heap_size)]
struct LevelRequest<'db> {
    #[returns(ref)]
    node: CollectionNode<'db>,
    #[returns(copy)]
    fixture: Definition<'db>,
    #[returns(ref)]
    name: Name,
}

/// see [`levels_reaching`]
#[salsa::tracked(
    returns(deref),
    cycle_initial = |_, _, _, _| Box::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn levels_reaching_query<'db>(
    db: &'db dyn Db,
    request: LevelRequest<'db>,
) -> Box<[SiteValue<'db>]> {
    let (node, fixture, name) = (request.node(db), request.fixture(db), request.name(db));
    let mut levels = Levels::new(db, node, name);
    let mut index = 0;
    // the first level is always reachable, unless the fixture is one of the name
    let mut reachable = true;
    // whether the level may be being set up when `fixture` asks
    let mut set_up = true;
    // the levels that are reachable, but for whether they can be set up, which is asked of them only
    // once `fixture` is known not to be of the name
    let mut reached: Vec<usize> = Vec::new();
    loop {
        let level = levels.at(index);
        let FixtureLookup::Found(found) = &level.lookup else {
            if reachable {
                reached.push(index);
            }
            break;
        };
        if found.iter().any(|(level, _)| *level == fixture) {
            // it asks for the one it overrides, and only that
            return site_value(levels.at(index + 1)).into_iter().collect();
        }
        if reachable {
            reached.push(index);
        }
        reachable = set_up
            && found
                .iter()
                .any(|(level, _)| may_ask_for(db, node, *level, fixture));
        set_up = set_up
            && found
                .iter()
                .any(|(level, _)| may_ask_for_name(db, node, *level, name));
        if !reachable && !set_up {
            break;
        }
        index += 1;
    }

    let mut values = Vec::new();
    // the fixtures of the levels before, which are being set up when `fixture` is given this one.
    // which of several that are equally viable is being set up is not known, so none of them is held,
    // and one registered more than once may be set up again
    let mut outer: Vec<Definition<'db>> = Vec::new();
    let mut held = 0;
    for index in reached {
        for level in &levels.found[held..index] {
            if let FixtureLookup::Found(found) = &level.lookup
                && let [(only, _)] = &**found
                && is_registered_once(db, node, *only)
            {
                outer.push(*only);
            }
        }
        held = index;
        let level = levels.at(index);
        let may_be_given = match &level.lookup {
            FixtureLookup::Found(found) if level.dynamic.is_none() => {
                let fixtures: Vec<Definition<'db>> =
                    found.iter().map(|(level, _)| *level).collect();
                may_finish_for(db, node, &fixtures, fixture, &outer)
            }
            _ => true,
        };
        if may_be_given {
            values.extend(site_value(level));
        }
    }
    values.into_boxed_slice()
}

/// the value a request takes from `level`, `None` where it is pytest's own `request` and no
/// binding of a dynamic value nearer may hold a fixture of the name
fn site_value<'db>(level: &ReplayedLookup<'db>) -> Option<SiteValue<'db>> {
    match &level.lookup {
        FixtureLookup::Found(found) => Some(SiteValue::Fixtures {
            fixtures: found
                .iter()
                .flat_map(|(fixture, found)| {
                    found
                        .readings()
                        .map(|(source, specialization)| SiteFixture {
                            definition: *fixture,
                            source,
                            specialization,
                        })
                })
                .collect(),
            dynamic: level.dynamic,
        }),
        FixtureLookup::Undetermined(unread) => Some(SiteValue::Undetermined(*unread)),
        FixtureLookup::Request | FixtureLookup::Missing if let Some(dynamic) = level.dynamic => {
            Some(SiteValue::Fixtures {
                fixtures: Box::default(),
                dynamic: Some(dynamic),
            })
        }
        FixtureLookup::Request => None,
        FixtureLookup::Missing => Some(SiteValue::Missing),
    }
}

/// the fixtures of one name pytest's lookup finds from a node, nearest first: each level is what
/// the fixtures of the one before it override
struct Levels<'a, 'db> {
    db: &'db dyn Db,
    node: &'a CollectionNode<'db>,
    name: &'a Name,
    /// the levels computed so far
    found: Vec<ReplayedLookup<'db>>,
}

impl<'a, 'db> Levels<'a, 'db> {
    fn new(db: &'db dyn Db, node: &'a CollectionNode<'db>, name: &'a Name) -> Self {
        Self {
            db,
            node,
            name,
            found: Vec::new(),
        }
    }

    fn at(&mut self, index: usize) -> &ReplayedLookup<'db> {
        let db = self.db;
        while self.found.len() <= index {
            let next = match self.found.last().map(|level| &level.lookup) {
                None => replayed_lookup(db, self.node, 0, None, self.name),
                Some(FixtureLookup::Found(found)) => {
                    let mut further: FxIndexMap<Definition<'db>, _> = FxIndexMap::default();
                    let mut undetermined = None;
                    let mut dynamic = None;
                    let before = &self.found[..self.found.len() - 1];
                    for (fixture, _) in found {
                        let is_asking_again = before.iter().any(|level| {
                            matches!(&level.lookup, FixtureLookup::Found(found)
                                if found.iter().any(|(found, _)| found == fixture))
                        });
                        let overridden =
                            replayed_override(db, self.node, *fixture, self.name, is_asking_again);
                        dynamic = dynamic.or(overridden.dynamic);
                        match overridden.lookup {
                            FixtureLookup::Found(overridden) => {
                                further.extend(overridden.iter().cloned());
                            }
                            FixtureLookup::Missing | FixtureLookup::Request => {}
                            FixtureLookup::Undetermined(unread) => {
                                undetermined.get_or_insert(unread);
                            }
                        }
                    }
                    let lookup = if let Some(unread) = undetermined {
                        FixtureLookup::Undetermined(unread)
                    } else if further.is_empty() {
                        FixtureLookup::Missing
                    } else {
                        FixtureLookup::Found(further.into_iter().collect())
                    };
                    ReplayedLookup { lookup, dynamic }
                }
                Some(FixtureLookup::Undetermined(unread)) => ReplayedLookup {
                    lookup: FixtureLookup::Undetermined(*unread),
                    dynamic: None,
                },
                Some(FixtureLookup::Missing | FixtureLookup::Request) => ReplayedLookup {
                    lookup: FixtureLookup::Missing,
                    dynamic: None,
                },
            };
            self.found.push(next);
        }
        &self.found[index]
    }
}

/// see [`ItemTree`]
fn item_tree<'db>(db: &'db dyn Db, item: Item<'db>) -> &'db ItemTree<'db> {
    super::project::assert_outside_home("pytest::verification::item_tree");
    item_tree_query(db, item)
}

/// see [`item_tree`]
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| ItemTree::given_up(Unread::Unsettled),
    heap_size = ruff_memory_usage::heap_size,
)]
fn item_tree_query<'db>(db: &'db dyn Db, item: Item<'db>) -> ItemTree<'db> {
    let node = item.node(db);
    let test = item.test(db);
    // pytest fails the item's collection, and passes it nothing
    if collection_fails(db, node) {
        return ItemTree::default();
    }
    // a class that is not seen may give the test any fixture
    if node.open {
        return ItemTree::given_up(Unread::UnseenClass(node.bindings.first().copied()));
    }
    let Some(test_function) = infer_definition_types(db, test).function_type(test) else {
        return ItemTree::given_up(Unread::Signature(test));
    };
    let Some(arguments) = fixture_argument_names(db, test_function) else {
        return ItemTree::given_up(Unread::Signature(test));
    };
    let module = node.module;
    let env = ProgramEnvironment::from_file(module);
    let sessions = session_plugins(db, module);
    // a plugin that is not read may do anything to the item. one whose only unread part is a
    // `pytest_generate_tests` hook that may parametrize any name passes a name directly at most,
    // which a `parametrize` mark that passes it does too, and pytest refuses
    if sessions.iter().any(SessionPlugins::plugins_unread) {
        return ItemTree::given_up(Unread::Plugins(module));
    }
    let generates_any = sessions
        .iter()
        .any(|session| session.unreadable().is_some());
    let conftests: Vec<ProgramFile<'db>> = searched_conftests(db, module)
        .iter()
        .map(|(conftest, _)| *conftest)
        .collect();
    // a hook that may make the item in pytest's place may make it with other fixtures
    if let Some(conftest) = conftests
        .iter()
        .find(|conftest| implements_hook(db, PluginScope::Module(**conftest), ITEM_HOOK))
    {
        return ItemTree::given_up(Unread::ItemHook(Some(*conftest)));
    }
    if sessions.iter().any(|session| session.item_hooks().other) {
        return ItemTree::given_up(Unread::ItemHook(None));
    }
    // a hook that calls the test in pytest's place may pass it anything, while the fixtures are
    // set up as pytest sets them up
    let calls_test = conftests
        .iter()
        .find(|conftest| {
            implements_non_wrapper_hook(db, PluginScope::Module(**conftest), PYFUNC_CALL_HOOK)
        })
        .map(|conftest| Unread::CallHook(Some(*conftest)))
        .or_else(|| {
            sessions
                .iter()
                .any(SessionPlugins::calls_tests)
                .then_some(Unread::CallHook(None))
        });

    let mut open = false;
    let mut initial: Vec<Name> = Vec::new();
    match serving_scopes(db, &node.classes, module, &conftests, sessions) {
        Some(scopes) => {
            for scope in scopes {
                match autouse_fixtures(db, scope) {
                    Some(names) => initial.extend(names),
                    None => open = true,
                }
            }
        }
        None => open = true,
    }
    for session in sessions {
        match session.usefixtures() {
            Some(names) => initial.extend(names.iter().cloned()),
            None => open = true,
        }
    }
    match usefixtures_names(db, &env, test_function, module, &node.classes) {
        Some(names) => initial.extend(names),
        None => open = true,
    }
    // a name a class patch may fill with a mock is one pytest leaves out of what it asks the
    // fixtures for (see `patch_may_fill`)
    let patched: Vec<(&Name, Definition<'db>)> = arguments
        .iter()
        .filter_map(|name| Some((name, patch_may_fill(db, &env, node, test_function, name)?)))
        .collect();
    initial.extend(
        arguments
            .iter()
            .filter(|name| !patched.iter().any(|(patched, _)| patched == name))
            .cloned(),
    );
    if sessions.iter().any(|session| session.item_hooks().anyio) && is_async(db, test_function) {
        initial.push(Name::new_static(ANYIO_BACKEND));
    }
    // a name a `pytest_generate_tests` hook adds is one pytest requests too
    match added_fixture_names(db, &node.classes, module, &conftests, sessions) {
        Some(names) => initial.extend(names),
        None => open = true,
    }

    let direct = item_direct_values(db, test, node);
    let indirect: FxHashMap<Name, DirectValues<'db>> = direct.indirect.iter().cloned().collect();
    let unread_marks = if has_unreadable_parametrize(db, &env, test_function) {
        Some(Unread::FunctionMarks(test))
    } else {
        direct.unread
    };
    let mut replay = Replay {
        db,
        env: &env,
        node,
        direct: direct.names.iter().cloned().collect(),
        indirect,
        unread_marks,
        generates_any,
        levels: FxHashMap::default(),
        finished: FxHashMap::default(),
        set_up: FxHashSet::default(),
        stack: Vec::new(),
        fixtures: Vec::new(),
        closure_names: FxHashSet::default(),
        params: FxHashMap::default(),
        passed_params: Vec::new(),
        fixture_values: Vec::new(),
        abstract_fixtures: Vec::new(),
        open,
    };
    let order = replay.closure(&initial);
    replay.closure_names = order.iter().cloned().collect();
    let mut test_values = Vec::new();
    let mut requested: FxHashMap<Name, Option<SiteValue<'db>>> = FxHashMap::default();
    for name in order {
        let value = replay.request(&name);
        requested.insert(name, value);
    }
    // the names the test passes `getfixturevalue`, as it runs, once every fixture above is set
    // up, and any name where its `request` escapes what is read
    if arguments.iter().any(|argument| argument == "request") {
        match asked_names(db, test) {
            Some(names) => {
                for extra in names.iter().filter(|extra| !arguments.contains(extra)) {
                    let value = match calls_test {
                        Some(calls_test) => Some(SiteValue::Undetermined(calls_test)),
                        None => replay
                            .request(extra)
                            .filter(|value| replay.may_be_given(extra, value)),
                    };
                    if let Some(value) = value {
                        replay.fixture_values.push((test, extra.clone(), value));
                    }
                }
            }
            None => replay.open = true,
        }
    }
    // the test is passed what pytest requested for it, before any fixture was being set up
    for argument in arguments {
        if let Some(calls_test) = calls_test {
            test_values.push((argument.clone(), SiteValue::Undetermined(calls_test)));
        } else if let Some((_, patching)) = patched.iter().find(|(patched, _)| *patched == argument)
        {
            test_values.push((
                argument.clone(),
                SiteValue::Undetermined(Unread::ClassPatch(*patching)),
            ));
        } else if let Some(Some(value)) = requested.get(argument) {
            test_values.push((argument.clone(), value.clone()));
        }
    }
    ItemTree {
        test: test_values.into_boxed_slice(),
        fixtures: replay.fixtures.into_boxed_slice(),
        params: replay.passed_params.into_boxed_slice(),
        fixture_values: replay.fixture_values.into_boxed_slice(),
        abstract_fixtures: replay.abstract_fixtures.into_boxed_slice(),
        open: replay.open,
        given_up: None,
    }
}

/// the class whose `mock.patch` may fill the parameter `name` of `test`, collected under `node`,
/// with a mock, if one may: a patch of a class between the node's class and the one that defines the
/// test (see [`super::inherited_class_patch`]), or a patch of a class that collects the
/// test anywhere, where the function its class holds is a patch's wrapper already. a class patch
/// patches each `test*` attribute `dir()` finds, and appends to the patches of a wrapper rather
/// than wrapping it again (`_patch.decorate_callable`), so that patch reaches the test under every
/// node that collects it
///
/// ```py
/// class TestBase:
///     @mock.patch("os.getcwd")
///     def test_it(self, getcwd, fx): ...  # `fx` is a mock under `TestBase` too
///
/// @mock.patch("os.getpid")
/// class TestPatched(TestBase): ...
/// ```
fn patch_may_fill<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    node: &CollectionNode<'db>,
    test: FunctionType<'db>,
    name: &Name,
) -> Option<Definition<'db>> {
    if let Some(patching) = inherited_class_patch(db, env, &node.classes, test, name) {
        return Some(patching);
    }
    if is_patched(db, test) == Some(false) {
        return None;
    }
    collecting_nodes(db, test.definition(db))
        .iter()
        .find_map(|(other, _)| inherited_class_patch(db, env, &other.classes, test, name))
}

/// the state of pytest's setup of one item (see the module docs)
struct Replay<'a, 'db> {
    db: &'db dyn Db,
    env: &'a ProgramEnvironment<'db>,
    node: &'a CollectionNode<'db>,
    /// what the item's `parametrize` marks pass directly, by name
    direct: FxHashMap<Name, DirectValues<'db>>,
    /// what the item's `parametrize` marks pass the fixture of a name indirectly, by name
    indirect: FxHashMap<Name, DirectValues<'db>>,
    /// a source of the item's marks that is not read, which may pass any name
    unread_marks: Option<Unread<'db>>,
    /// a `pytest_generate_tests` hook of a plugin may parametrize any name
    generates_any: bool,
    /// the levels of each name looked up so far
    levels: FxHashMap<Name, Vec<ReplayedLookup<'db>>>,
    /// what the fixtures of each name pytest finished setting up last pass
    finished: FxHashMap<Name, SiteValue<'db>>,
    /// the fixtures set up, which pytest sets up once for the item
    set_up: FxHashSet<Definition<'db>>,
    /// the names of the fixtures being set up, outermost first
    stack: Vec<Name>,
    fixtures: Vec<(Definition<'db>, Name, SiteValue<'db>)>,
    /// the names pytest computes for the item (see [`Replay::closure`])
    closure_names: FxHashSet<Name>,
    /// what pytest passes a fixture set up under each name as its `request.param`, computed so far
    params: FxHashMap<Name, Option<SiteValue<'db>>>,
    /// what each fixture set up is passed as its `request.param`, with the name it is set up under
    passed_params: Vec<(Definition<'db>, Name, SiteValue<'db>)>,
    /// what `getfixturevalue` gives each name a function passes it, by the function
    fixture_values: Vec<(Definition<'db>, Name, SiteValue<'db>)>,
    abstract_fixtures: Vec<(Definition<'db>, Name)>,
    open: bool,
}

impl<'db> Replay<'_, 'db> {
    /// the fixtures of `name` at `index` levels out from the node. a binding of a dynamic value
    /// that may hold a fixture of the name holds one that may ask for any fixture, in any order,
    /// so it leaves the item open
    fn level(&mut self, name: &Name, index: usize) -> ReplayedLookup<'db> {
        let levels = self.levels.entry(name.clone()).or_default();
        if levels.len() <= index {
            let mut computed = Levels {
                db: self.db,
                node: self.node,
                name,
                found: std::mem::take(levels),
            };
            computed.at(index);
            *levels = computed.found;
        }
        let level = levels[index].clone();
        self.open |= level.dynamic.is_some();
        level
    }

    /// what other than a fixture or a `parametrize` mark that is read may pass `name`, if anything
    fn supplied_otherwise(&self, name: &Name) -> Option<Unread<'db>> {
        let modules: Vec<(ProgramFile<'db>, bool)> = std::iter::once((self.node.module, true))
            .chain(
                searched_conftests(self.db, self.node.module)
                    .iter()
                    .copied(),
            )
            .collect();
        self.unread_marks
            .or_else(|| {
                may_be_supplied_otherwise(
                    self.db,
                    self.env,
                    self.node.module,
                    &self.node.classes,
                    &modules,
                    name,
                    &Requester::Fixture(&DirectNames::default()),
                )
            })
            .or_else(|| self.generates_any.then_some(Unread::GenerateTests(None)))
    }

    /// the names pytest computes for the item from `initial`, in the order it requests them
    /// (`getfixtureclosure`): each name once, in the order a walk of what each fixture asks for
    /// meets it, sorted by the scope of the fixture found for it, widest first. a name a
    /// `parametrize` mark passes directly has no fixture, and sorts as a function's
    fn closure(&mut self, initial: &[Name]) -> Vec<Name> {
        let mut closure: FxIndexSet<Name> = FxIndexSet::default();
        let mut indices: FxHashMap<Name, usize> = FxHashMap::default();
        for name in initial {
            self.walk(name, &mut closure, &mut indices);
        }
        let mut sorted: Vec<(FixtureScope, Name)> = Vec::with_capacity(closure.len());
        for name in closure {
            let scope = if self.direct.contains_key(&name) {
                Some(FixtureScope::Function)
            } else {
                match self.level(&name, 0).lookup {
                    FixtureLookup::Found(found) => found.first().and_then(|(fixture, _)| {
                        fixture_declaration(self.db, *fixture).as_ref()?.scope()
                    }),
                    FixtureLookup::Request
                    | FixtureLookup::Missing
                    | FixtureLookup::Undetermined(_) => Some(FixtureScope::Function),
                }
            };
            // a scope decided as pytest runs leaves the order unknown
            let scope = scope.unwrap_or_else(|| {
                self.open = true;
                FixtureScope::Function
            });
            sorted.push((scope, name));
        }
        sorted.sort_by_key(|(scope, _)| std::cmp::Reverse(*scope));
        sorted.into_iter().map(|(_, name)| name).collect()
    }

    /// `traverse_fixture_closure`'s walk from `name`: a fixture asking for its own name asks for
    /// the one it overrides, so each visit of a name goes one level further out
    fn walk(
        &mut self,
        name: &Name,
        closure: &mut FxIndexSet<Name>,
        indices: &mut FxHashMap<Name, usize>,
    ) {
        let index = indices.get(name).copied();
        // the nearest level was walked already
        if index == Some(0) && closure.contains(name) {
            return;
        }
        closure.insert(name.clone());
        if self.direct.contains_key(name) || name == "request" {
            return;
        }
        let index = index.unwrap_or(0);
        let FixtureLookup::Found(found) = self.level(name, index).lookup else {
            return;
        };
        indices.insert(name.clone(), index + 1);
        for (fixture, _) in &found {
            let Some((asked, _)) = fixture_requests(self.db, *fixture, RoleReading::Collected)
            else {
                self.open = true;
                continue;
            };
            for asked in &asked {
                self.walk(asked, closure, indices);
            }
        }
        indices.insert(name.clone(), index);
    }

    /// what pytest passes a request of `name` made now, setting up the fixtures it finds, `None`
    /// where it is pytest's own `request`
    fn request(&mut self, name: &Name) -> Option<SiteValue<'db>> {
        if name == "request" {
            return None;
        }
        if let Some(direct) = self.direct.get(name) {
            return Some(match direct {
                DirectValues::Read(values) => SiteValue::Direct(values.clone()),
                DirectValues::Unread => SiteValue::Undetermined(Unread::MarkValues),
            });
        }
        if let Some(unread) = self.supplied_otherwise(name) {
            return Some(SiteValue::Undetermined(unread));
        }
        if let Some(finished) = self.finished.get(name) {
            return Some(finished.clone());
        }
        let index = self.stack.iter().filter(|being| *being == name).count();
        let level = self.level(name, index);
        let value = site_value(&level)?;
        if let FixtureLookup::Found(found) = &level.lookup {
            for (fixture, _) in found {
                self.set_up(*fixture, name);
            }
            self.finished.insert(name.clone(), value.clone());
        }
        Some(value)
    }

    /// whether `getfixturevalue(name)` may give `value`, what the request of `name` takes: pytest
    /// refuses to set up a fixture that declares `params` for a name it computes no parameter
    /// for, a name only `getfixturevalue` asks for, and the call then raises rather than give
    /// anything
    fn may_be_given(&mut self, name: &Name, value: &SiteValue<'db>) -> bool {
        let SiteValue::Fixtures { fixtures, .. } = value else {
            return true;
        };
        self.param(name).is_some()
            || fixtures.iter().all(|fixture| {
                matches!(
                    declared_params(self.db, fixture.definition),
                    Some(DeclaredParams::None)
                )
            })
    }

    /// what pytest passes each fixture it sets up under `name` as its `request.param`, the
    /// parameter the item's case holds for the name (`FixtureRequest._compute_fixture_value`),
    /// `None` where it holds none, and the fixture's read of it fails the test
    ///
    /// pytest's own `pytest_generate_tests` gives the case one for a name it computes for the item,
    /// and none for a name only `getfixturevalue` asks for: a `parametrize` mark of the test that
    /// names the name takes precedence, and one that passes it indirectly passes its values;
    /// otherwise it walks the fixtures of the name from the nearest out, and takes the `params` of
    /// the first that declares any, while each fixture before it asks for the one it overrides.
    /// every fixture of the name set up for the item is passed the same parameter. a binding of a
    /// dynamic value that may hold a fixture of the name passes a parameter of a dynamic type,
    /// which any type admits, so the walk goes on past it to the fixtures behind it
    fn param(&mut self, name: &Name) -> Option<SiteValue<'db>> {
        if let Some(param) = self.params.get(name) {
            return param.clone();
        }
        let param = self.compute_param(name);
        self.params.insert(name.clone(), param.clone());
        param
    }

    fn compute_param(&mut self, name: &Name) -> Option<SiteValue<'db>> {
        // in an open item, a name may be computed for it that the replay did not meet
        if !self.open && !self.closure_names.contains(name) {
            return None;
        }
        if let Some(indirect) = self.indirect.get(name) {
            return Some(match indirect {
                DirectValues::Read(values) => SiteValue::Direct(values.clone()),
                DirectValues::Unread => SiteValue::Undetermined(Unread::MarkValues),
            });
        }
        let mut values: FxIndexSet<PassedValue<'db>> = FxIndexSet::default();
        let mut index = 0;
        loop {
            let found = match self.level(name, index).lookup {
                FixtureLookup::Found(found) => found,
                FixtureLookup::Undetermined(unread) => {
                    return Some(SiteValue::Undetermined(unread));
                }
                FixtureLookup::Missing | FixtureLookup::Request => break,
            };
            // of fixtures that are equally viable, the walk goes on past any that asks for the
            // one it overrides
            let mut goes_on = false;
            for (fixture, _) in &found {
                match declared_params(self.db, *fixture) {
                    None => {
                        return Some(SiteValue::Undetermined(Unread::Parametrization(*fixture)));
                    }
                    Some(DeclaredParams::Values(declared)) => {
                        values.extend(declared.iter().copied());
                    }
                    Some(DeclaredParams::None) => {
                        let Some((asked, _)) =
                            fixture_requests(self.db, *fixture, RoleReading::Collected)
                        else {
                            return Some(SiteValue::Undetermined(Unread::Parametrization(
                                *fixture,
                            )));
                        };
                        goes_on |= asked.contains(name);
                    }
                }
            }
            if !goes_on {
                break;
            }
            index += 1;
        }
        (!values.is_empty()).then(|| SiteValue::Direct(values.into_iter().collect()))
    }

    /// sets the fixture `fixture` up under `name`, requesting each name it asks for, unless it is
    /// set up already
    fn set_up(&mut self, fixture: Definition<'db>, name: &Name) {
        if !self.set_up.insert(fixture) {
            return;
        }
        let Some((asked, function)) = fixture_requests(self.db, fixture, RoleReading::Collected)
        else {
            self.open = true;
            return;
        };
        // a fixture a call of `pytest.fixture` declares is checked through its function
        if function.is_some()
            && matches!(fixture.kind(self.db), DefinitionKind::Function(_))
            && let Some(param) = self.param(name)
        {
            self.passed_params.push((fixture, name.clone(), param));
        }
        if let Some(function) = function
            && definition_abstractness(self.db, self.env, fixture) == Abstractness::Abstract
            && function.has_trivial_body(self.db)
        {
            self.abstract_fixtures.push((fixture, name.clone()));
        }
        self.stack.push(name.clone());
        for asked in &asked {
            let value = self.request(asked);
            // a fixture a call of `pytest.fixture` declares is checked through its function
            if function.is_some()
                && matches!(fixture.kind(self.db), DefinitionKind::Function(_))
                && let Some(value) = value
            {
                self.fixtures.push((fixture, asked.clone(), value));
            }
        }
        // the names it passes `getfixturevalue`, as it runs, and any name where its `request`
        // escapes what is read
        if asked.iter().any(|asked| asked == "request") {
            match asked_names(self.db, fixture) {
                Some(names) => {
                    for extra in names.iter().filter(|extra| !asked.contains(extra)) {
                        if let Some(value) = self.request(extra)
                            && function.is_some()
                            && matches!(fixture.kind(self.db), DefinitionKind::Function(_))
                            && self.may_be_given(extra, &value)
                        {
                            self.fixture_values.push((fixture, extra.clone(), value));
                        }
                    }
                }
                None => self.open = true,
            }
        }
        self.stack.pop();
    }
}
