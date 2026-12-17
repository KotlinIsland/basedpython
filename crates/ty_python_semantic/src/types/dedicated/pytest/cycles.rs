//! pins that pytest support never ties a project into one salsa cycle
//!
//! the inference of a function's body asks pytest what fills its unannotated parameters, and the
//! declarations of a project read bodies (inferred return types, `NoReturn` reachability,
//! abstractness, implicit attributes, variance). an answer read off the whole project joins every
//! test module into one cycle with the bodies that ask, which panics with "too many cycle
//! iterations" when the cycle fails to settle, or with "dependency graph cycle" where a query in it
//! has no cycle recovery, and holds provisional results for the whole project while it iterates.
//! each body's question is answered from its home: its module, its enclosing classes, the
//! conftests above it and the session's plugins

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc;
use std::time::Duration;

use ruff_db::files::system_path_to_file;
use ruff_python_ast::name::Name;
use ty_python_core::definition::DefinitionKind;
use ty_python_core::{ProgramFile, semantic_index, use_def_map};

use super::{
    autouse_fixtures_of_tests, collected_pytest_tests, fixture_bindings_for_parameter,
    indirect_fixture_requests, literal_fixture_requests, pytest_test_cases,
    unread_fixture_request_conflict,
};
use crate::Db;
use crate::db::tests::{TestDb, TestDbBuilder};

/// the project queries (see [`super::classification`]) a check of [`PROJECT`] does not run, each
/// with why. every other project query runs in it, and none may run beneath the head of a cycle.
/// this sees a query where it executes: one already computed before a cycle forms and read again
/// inside it emits no event, which the debug assertion of every project query covers (see
/// [`super::project`])
const UNRUN_PROJECT_QUERIES: &[(&str, &str)] = &[
    (
        "request_params_query",
        "its readers need what a fixture's request is passed, which is undetermined where the \
         project has no python environment: the session's plugins are not known, and any of them \
         may define a fixture of any name",
    ),
    (
        "session_may_have_loop_factories_query",
        "it is read only for a test pytest-asyncio may parametrize, and the project's environment \
         holds no pytest-asyncio",
    ),
];

/// a cycle that has not settled after this many executions of its head is not settling
const EXECUTION_BOUND: u8 = 8;

/// how long one check of the project may take before it is taken for a cycle that never settles
const TIMEOUT: Duration = Duration::from_secs(120);

/// pytest's own stubs, in the shapes the cycles went through: `MarkDecorator.__call__` binds the
/// decorated function's type, and `fixture` returns a `FixtureFunctionDefinition`, or a
/// `FixtureFunctionMarker` that returns one
const PYTEST_STUBS: &[(&str, &str)] = &[
    (
        "/.venv/lib/python3.13/site-packages/_pytest/__init__.pyi",
        "",
    ),
    (
        "/.venv/lib/python3.13/site-packages/_pytest/fixtures.pyi",
        r#"
from typing import Any, Callable, Generic, ParamSpec, TypeVar, overload

P = ParamSpec("P")
R = TypeVar("R")

class FixtureFunctionDefinition(Generic[P, R]):
    def __call__(self, *args: P.args, **kwargs: P.kwargs) -> R: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[P, R]) -> FixtureFunctionDefinition[P, R]: ...

class FixtureRequest:
    param: Any
    def getfixturevalue(self, argname: str) -> Any: ...

@overload
def fixture(function: Callable[P, R]) -> FixtureFunctionDefinition[P, R]: ...
@overload
def fixture(
    function: None = None, *, scope: Any = ..., params: Any = None, autouse: bool = False
) -> FixtureFunctionMarker: ...
"#,
    ),
    (
        "/.venv/lib/python3.13/site-packages/_pytest/_version.py",
        "version_tuple = (9, 2, 0)\n",
    ),
    (
        "/.venv/lib/python3.13/site-packages/_pytest/config/__init__.py",
        "default_plugins = ()\nbuiltin_plugins = {*default_plugins}\n",
    ),
    (
        "/.venv/lib/python3.13/site-packages/_pytest/mark/__init__.pyi",
        "from _pytest.mark.structures import MarkDecorator as MarkDecorator\n",
    ),
    (
        "/.venv/lib/python3.13/site-packages/_pytest/mark/structures.pyi",
        r#"
from typing import Any, Callable, TypeVar, overload

Markable = TypeVar("Markable", bound=Callable[..., object] | type)

class MarkDecorator:
    @overload
    def __call__(self, arg: Markable) -> Markable: ...
    @overload
    def __call__(self, *args: object, **kwargs: object) -> MarkDecorator: ...

class _ParametrizeMarkDecorator(MarkDecorator):
    def __call__(self, argnames: str, argvalues: object, **kwargs: object) -> MarkDecorator: ...

class _UsefixturesMarkDecorator(MarkDecorator):
    def __call__(self, *fixtures: str) -> MarkDecorator: ...

class MarkGenerator:
    parametrize: _ParametrizeMarkDecorator
    usefixtures: _UsefixturesMarkDecorator
    def __getattr__(self, name: str) -> MarkDecorator: ...
"#,
    ),
    (
        "/.venv/lib/python3.13/site-packages/pytest/__init__.pyi",
        r#"
from _pytest.fixtures import FixtureRequest as FixtureRequest, fixture as fixture
from _pytest.mark.structures import MarkDecorator as MarkDecorator, MarkGenerator

mark: MarkGenerator
"#,
    ),
];

/// every shape that has tied a project into one cycle, in one project
const PROJECT: &[(&str, &str)] = &[
    // astropy's shape: collecting a test module reads the session's hooks, and typing
    // `conf.reset()` in a conftest hook constructs `Conf`, whose attribute calls `Item(1)`, whose
    // `__init__` takes its parameter's bound from its body, which asks whether `__init__` is a test.
    // `other` is a fixture no scope here defines, looked up at every node; `test_b` reads it while
    // defining a class, and `Base` is an abstract class with a fixture asking for it. the second,
    // empty test module makes the package collected as a whole
    (
        "/src/pkg/test_hooks.py",
        r#"
import abc

import pytest

def test_a(other):
    pass

def test_b(other):
    class C(other):
        pass

class Base(abc.ABC):
    @pytest.fixture
    def thing(self, other):
        ...
"#,
    ),
    ("/src/pkg/test_empty.py", ""),
    (
        "/src/conftest.py",
        r#"
from lib import conf

def pytest_configure():
    conf.reset()
"#,
    ),
    ("/src/lib/__init__.py", "from .impl import *\n"),
    (
        "/src/lib/impl.py",
        r#"
class Item:
    def __init__(self, a):
        pass

class Conf:
    x = Item(1)

conf = Conf()
"#,
    ),
    // the user's shape: collecting a test module asks whether a module-level call can end the
    // module, which infers the method's body, which asks whether the method is a test
    (
        "/src/tests/helpers.py",
        r#"
class Helper:
    def run(self, x):
        return x

    def build(self, spec):
        return Helper()

def cases():
    return [Helper().run(1), Helper().run(2)]
"#,
    ),
    (
        "/src/tests/test_crash_shape.py",
        r#"
from tests.helpers import Helper, cases

import pytest

ready = Helper().run(1)
built = Helper().build("spec")

@pytest.mark.parametrize("value", cases())
def test_value(value):
    assert value

def test_ready():
    assert ready
"#,
    ),
    // a module binding bound to a call is read as a possible alias of a test
    (
        "/src/tests/test_aliases.py",
        r#"
from tests.helpers import Helper

def make_test():
    def test_made(thing):
        return thing
    return test_made

test_alias = make_test()
test_bound = Helper().run
"#,
    ),
    // one base shared by every test class, generic so its variance reads its methods, with an
    // implicit attribute assigned from a fixture and an abstract test a subclass overrides
    (
        "/src/tests/base.py",
        r#"
import abc

import pytest

class Root[M]:
    def item_of(self, value):
        return value

class Base[M](Root[M], abc.ABC):
    @pytest.fixture
    def db(self) -> str:
        return "db"

    def test_shared(self, db, item):
        self.seen = db
        self.item = item

    def helper(self, thing):
        return self.item_of(thing)

    @abc.abstractmethod
    def test_contract(self, client): ...

class Mixin:
    def test_mixed(self, other):
        return other

    def mix(self, value):
        return value
"#,
    ),
    (
        "/src/tests/conftest.py",
        r#"
import pytest

pytest_plugins = ["tests.plugin_fixtures"]

@pytest.fixture
def client(db):
    return [db]

@pytest.fixture
def other(client):
    return client

def pytest_custom_hook():
    pass

# a plugin a hook registers, whose own hooks register a marker
class MarkerPlugin:
    def pytest_configure(self, config):
        config.addinivalue_line("markers", "slow: a slow test")

def pytest_configure(config):
    config.pluginmanager.register(MarkerPlugin())
"#,
    ),
    // a plugin module of the project, which the conftest above names in `pytest_plugins`: what its
    // unannotated fixtures provide is read from their bodies, which call the helpers a test module
    // calls at module level, and ask for each other at their home, the session's plugins
    (
        "/src/tests/plugin_fixtures.py",
        r#"
import pytest

from tests.helpers import Helper

@pytest.fixture
def made(built):
    return Helper().run(built)

@pytest.fixture
def built():
    return Helper().build("plugin")
"#,
    ),
    (
        "/src/tests/test_plugin_fixtures.py",
        r#"
from tests.helpers import Helper

class TestMade:
    def test_made(self, made, built):
        self.seen = Helper().run(made)
        return built
"#,
    ),
    // the rest of what pytest's support reads off the project: a fixture named in a string, a mark
    // whose name pytest refuses as a misspelling of `parametrize`, a `parametrize` mark naming
    // what only the test's fixtures ask for, and (in the conftest above) a hook pytest does not
    // specify. `request.param` is not read: with no python environment the session's plugins are
    // not known, and any of them may bind `request`
    (
        "/src/tests/test_features.py",
        r#"
import pytest

@pytest.mark.usefixtures("client")
@pytest.mark.parameterize
def test_features(other):
    pass

# a name the test's fixtures ask for, not the test itself
@pytest.mark.parametrize("db", ["parametrized"])
def test_closure(client):
    pass
"#,
    ),
    (
        "/src/tests/test_a.py",
        r#"
from unittest import mock

import pytest

from tests.base import Base, Mixin

class TestA(Base[int], Mixin):
    @pytest.fixture
    def item(self):
        return self.helper(1)

    def test_contract(self, client):
        return self.mix(client)

    @mock.patch("os.getcwd")
    def test_patched(self, getcwd, db):
        return self.seen
"#,
    ),
    (
        "/src/tests/test_b.py",
        r#"
from typing import final

import pytest

from tests.base import Base

@final
class TestB(Base[str]):
    @pytest.fixture
    def item(self):
        return self.helper("b")

    # overrides the base's `str` fixture with what its body returns, which the base's
    # `test_shared` is checked against where `TestB` collects it
    @pytest.fixture
    def db(self):
        return self.helper(1)

    def test_contract(self, client):
        return client
"#,
    ),
    // mlflow's shape: a chain of conftest fixtures every test module sees, and fixtures and tests
    // whose bodies hold a nested function under an attribute decorator. reading which fixtures a
    // module binds visits the nested definition, whose decorator's inference asks whether an
    // enclosing function is `@no_type_check`, which infers the enclosing fixture's definition,
    // applying `@pytest.fixture` to its signature, which infers its body, whose parameter looks the
    // next fixture up
    (
        "/src/tests/chain/conftest.py",
        r#"
import pytest

@pytest.fixture
def g0():
    return 0

@pytest.fixture
def g1(g0):
    return g0

@pytest.fixture
def g2(g1):
    return g1

@pytest.fixture
def g3(g2):
    return g2
"#,
    ),
    (
        "/src/tests/chain/decorators.py",
        "def deco(f):\n    return f\n",
    ),
    (
        "/src/tests/chain/test_chain_a.py",
        r#"
import pytest

from tests.chain import decorators

@pytest.fixture
def fix(g3):
    @decorators.deco
    def inner():
        pass

    return g3

def test_it(fix):
    @decorators.deco
    def inner():
        pass
"#,
    ),
    (
        "/src/tests/chain/test_chain_b.py",
        r#"
import pytest

from tests.chain import decorators

@pytest.fixture
def fix(g2):
    @decorators.deco
    def inner():
        pass

    return g2

def test_it(fix):
    pass
"#,
    ),
    (
        "/src/tests/test_c.by",
        r#"
import pytest

from tests.base import Base

abstract class TestC(Base[bytes]):
    @pytest.fixture
    def item(self):
        return self.helper(b"c")

    def test_contract(self, client):
        return client
"#,
    ),
];

/// what ran beneath the head of one cycle, from the head's execution to the cycle's finalization,
/// and how many times the head executed
#[derive(Debug)]
struct Cycle {
    head: String,
    executions: u8,
    ran: BTreeSet<String>,
}

/// what the editor reads of pytest's support for `file`, outside any check: its tests' cases and
/// autouse fixtures, the fixtures its parameters and strings name, and whether renaming a fixture
/// conflicts there
fn read_as_the_editor_does(db: &TestDb, file: ProgramFile<'_>) {
    for test in collected_pytest_tests(db, file) {
        pytest_test_cases(db, &test);
    }
    for scope in semantic_index(db, file).scope_ids() {
        for (_, definition, _) in use_def_map(db, scope).definitions_with_usage() {
            if matches!(definition.kind(db), DefinitionKind::Parameter(_)) {
                fixture_bindings_for_parameter(db, definition);
            }
        }
    }
    autouse_fixtures_of_tests(db, file);
    literal_fixture_requests(db, file);
    indirect_fixture_requests(db, file);
    unread_fixture_request_conflict(
        db,
        file,
        &Name::new_static("db"),
        &Name::new_static("renamed"),
    );
}

fn query_name(debug: &str) -> &str {
    debug.split_once('(').map_or(debug, |(name, _)| name)
}

fn project_db() -> anyhow::Result<TestDb> {
    let mut builder = TestDbBuilder::new()
        .with_third_party_packages()
        .with_project_files();
    for (path, source) in PYTEST_STUBS {
        builder = builder.with_file(path, source);
    }
    for (path, source) in PROJECT {
        builder = builder.with_file(path, source);
    }
    builder.build()
}

/// checks every file of the project, `first` before the rest, then reads each as the editor does,
/// and reads its cycles off salsa's events, with the names of every query that executed
///
/// a cycle spans the events from its head's `WillExecute` to its `DidFinalizeCycle`. salsa emits
/// `WillIterateCycle` only from the second iteration on, and a cycle that settles at once emits
/// none, so the span starts at the head's own execution. it also holds what the head reached for
/// the first time without being in the cycle, which is what the plan forbids anyway: no project
/// query runs beneath a query that heads a cycle. spans of independent cycles may nest
fn check_project_cycles(first: usize) -> anyhow::Result<(Vec<Cycle>, BTreeSet<String>)> {
    let mut db = project_db()?;
    db.clear_salsa_events();
    let order = std::iter::once(first).chain((0..PROJECT.len()).filter(|index| *index != first));
    let mut files = Vec::new();
    for index in order {
        let file = system_path_to_file(&db, PROJECT[index].0)?;
        db.check_file(file);
        files.push(file);
    }
    for file in files {
        read_as_the_editor_does(&db, db.program_file(file));
    }
    let events = db.take_salsa_events();
    salsa::attach(&db, || {
        let executed: Vec<_> = events
            .iter()
            .map(|event| match event.kind {
                salsa::EventKind::WillExecute { database_key } => Some(database_key),
                _ => None,
            })
            .collect();
        let name_of = |key| query_name(&format!("{key:?}")).to_owned();
        let cycles = events
            .iter()
            .enumerate()
            .filter_map(|(end, event)| match event.kind {
                salsa::EventKind::DidFinalizeCycle {
                    database_key,
                    iteration,
                } => Some((end, database_key, iteration)),
                _ => None,
            })
            .map(|(end, head, iteration)| {
                let start = executed[..end]
                    .iter()
                    .rposition(|key| *key == Some(head))
                    .ok_or_else(|| {
                        anyhow::anyhow!("the cycle of {head:?} finalized without executing")
                    })?;
                Ok(Cycle {
                    head: name_of(head),
                    executions: iteration.saturating_add(1),
                    ran: executed[start..end]
                        .iter()
                        .flatten()
                        .map(|key| name_of(*key))
                        .collect(),
                })
            })
            .collect::<anyhow::Result<_>>()?;
        let ran = executed.iter().flatten().map(|key| name_of(*key)).collect();
        Ok((cycles, ran))
    })
}

/// the shapes above check without a project query beneath the head of any cycle, and every cycle
/// settles, whichever file is checked first. each check runs on its own thread, so that a cycle
/// that never settles fails the test rather than hanging it
#[test]
fn pytest_support_never_ties_the_project_into_one_cycle() {
    let project_queries = super::classification::classify_pytest_support()
        .unwrap_or_else(|errors| panic!("{}", errors.join("\n")))
        .project;
    let mut failures = Vec::new();
    let mut ran_anywhere = BTreeSet::new();
    // each finding, with the first files it is found from
    let mut beneath: BTreeMap<(String, Vec<String>), BTreeSet<&str>> = BTreeMap::new();
    let mut unsettled: BTreeMap<(String, u8), BTreeSet<&str>> = BTreeMap::new();
    for (first, &(entry, _)) in PROJECT.iter().enumerate() {
        let (sender, receiver) = mpsc::channel();
        std::thread::Builder::new()
            .stack_size(ruff_db::STACK_SIZE)
            .spawn(move || {
                let _ = sender.send(check_project_cycles(first).map_err(|error| error.to_string()));
            })
            .expect("the checking thread starts");
        let (cycles, ran) = match receiver.recv_timeout(TIMEOUT) {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => {
                failures.push(format!("checking from `{entry}` failed: {error}"));
                continue;
            }
            // the check is still running, and would slow every check after it
            Err(mpsc::RecvTimeoutError::Timeout) => {
                failures.push(format!(
                    "checking from `{entry}` took over {} seconds",
                    TIMEOUT.as_secs()
                ));
                break;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                failures.push(format!(
                    "checking from `{entry}` panicked (its message is printed above)"
                ));
                continue;
            }
        };
        ran_anywhere.extend(ran);
        for cycle in cycles {
            let project: Vec<_> = cycle
                .ran
                .iter()
                .filter(|name| project_queries.contains(*name))
                .cloned()
                .collect();
            if !project.is_empty() {
                beneath
                    .entry((cycle.head.clone(), project))
                    .or_default()
                    .insert(entry);
            }
            if cycle.executions > EXECUTION_BOUND {
                unsettled
                    .entry((cycle.head, cycle.executions))
                    .or_default()
                    .insert(entry);
            }
        }
    }

    for query in &project_queries {
        let listed = UNRUN_PROJECT_QUERIES
            .iter()
            .any(|(unrun, _)| *unrun == query.as_str());
        match (ran_anywhere.contains(query), listed) {
            (false, false) => failures.push(format!(
                "the project query `{query}` never ran: give `PROJECT` a shape that runs it, or \
                 list it in `UNRUN_PROJECT_QUERIES` with why none can"
            )),
            (true, true) => failures.push(format!(
                "the project query `{query}` ran, though `UNRUN_PROJECT_QUERIES` lists it"
            )),
            _ => {}
        }
    }
    for (query, _) in UNRUN_PROJECT_QUERIES {
        if !project_queries.contains(*query) {
            failures.push(format!(
                "`UNRUN_PROJECT_QUERIES` lists `{query}`, which is no project query"
            ));
        }
    }
    for ((head, project), entries) in beneath {
        failures.push(format!(
            "beneath the head of a `{head}` cycle ran {project:?}, checking first {entries:?}"
        ));
    }
    for ((head, executions), entries) in unsettled {
        failures.push(format!(
            "a `{head}` cycle executed its head {executions} times, checking first {entries:?}"
        ));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
