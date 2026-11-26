# pytest support

basedpython understands pytest's fixture system. fixture parameters are typed from the fixtures they request, and tests using basedpython features work at runtime.

## what works

### fixtures and dependency injection

- fixture parameters resolve correctly by name
- go to definition, find references and hover follow the same resolution the checker types a parameter by, so a parameter goes to the fixture whose type it takes, and one pytest doesn't ask a fixture for, or that the checker leaves untyped, goes to none
- only the parameters pytest asks the fixtures for are resolved: those it can pass by keyword that have no default. the receiver of a fixture method isn't one, unless a `staticmethod` holds it
- `mock.patch`: the parameters a `unittest.mock` patch decorator fills with the mocks it makes aren't fixtures, and the rest are resolved as usual. a patch given a `new` that may be `mock.DEFAULT` leaves the whole test unchecked
- an unannotated parameter takes the fixture's type, so the body sees `int` rather than `Unknown` for a fixture returning `int` — no annotation needed just to get checking
- fixture type mismatches are caught: if a test requests `db: Database` but the fixture provides `Connection`, you'll get a type error
- builtin fixtures: `tmp_path`, `monkeypatch`, `capsys`, `cache`, and every other fixture pytest's own plugins provide have their declared types
- plugin fixtures: the fixtures of installed plugins, such as pytest-django's `client` and `db` or pytest-mock's `mocker`, resolve, take the return types they declare and go to their definitions. one that declares none stays untyped. a plugin a `conftest.py` names in `pytest_plugins` counts too, and one disabled by `-p no:<name>` or `--disable-plugin-autoload` in the configuration's `addopts` doesn't
- yield fixtures: a fixture that yields provides what it yields, so `Iterator[T]` and `Generator[T, ...]` unwrap to `T`. one that returns an iterator without yielding provides the iterator, and one with a decorator below `@pytest.fixture` stays untyped, since that decorator decides what it returns
- generic fixtures: nothing solves a fixture's own type variables when pytest calls it, so a fixture returning `list[T]` provides `list[Unknown]`, and one returning `T` leaves the parameter untyped
- async fixtures: pytest itself fails a test that requests an `async def` fixture, so one provides what pytest-asyncio awaits from it, a coroutine's return or an async generator's first yield, when pytest-asyncio is known to run it. that's every async fixture in auto mode (`asyncio_mode = "auto"` in the configuration, or `--asyncio-mode=auto` in its `addopts`), and in any mode the ones `@pytest_asyncio.fixture` declares. anyio's plugin, which httpx, starlette and FastAPI bring in, sets an async fixture up itself when the test's fixtures include `anyio_backend`, and passes what it awaits from it too, so it changes nothing. otherwise, or when a `conftest.py` or another plugin implements `pytest_fixture_setup` and may set the fixture up in pytest-asyncio's place, the parameter stays untyped
- `@pytest_asyncio.fixture` declares a fixture as `@pytest.fixture` does, `name=` included, whether or not pytest-asyncio is registered
- imported fixtures: a fixture a test module or `conftest.py` imports, by name or with a star import, is one it provides, under the name it's imported as unless its decorator names it. a star import leaves out the names that start with an underscore, as python does. a name imported from where it's bound to something that certainly isn't a fixture, such as a plain function, a class, a constant or a module, is reported, as pytest fails it. one that may hold a fixture, such as what a call returns, is neither typed nor reported
- test classes: the test methods of a collected `Test*` class are typed and checked like test functions. their requests resolve through the class, its bases and the classes it's nested in before the module, and a class's `parametrize` mark supplies its names to every method. a class decorated with anything but a mark, or whose `pytestmark` or `pytest_generate_tests` may parametrize anything, leaves the names it may supply unreported
- tests collected more than once: pytest collects a test method again under every `Test*` class that inherits it, and a test function or class again in every test module that holds it, by importing it or otherwise. a test's requests resolve under each class and module it's collected in, so a parameter takes what any of them gives it: a test method whose subclass overrides the fixture it asks for gets both types. a request no fixture answers under one of them is reported, naming the class or module pytest collects the failing test under, and a `parametrize` mark's name is checked against what any of them uses
- fixture shadowing: fixtures in the current module take precedence over conftest, and both over plugins. a name a module or conftest assigns, or imports from something that isn't a fixture, is not looked up in plugins. a name parametrized directly, by a mark, a `pytestmark` or a `pytest_generate_tests` hook of the module, a class, a conftest or a plugin, shadows every fixture of its name, as pytest gives it a fixture of its own
- conftests: a `conftest.by` holds fixtures as a `conftest.py` does. pytest loads no conftest above the directory of its configuration file, so neither is looked up. without a configuration file, pytest 8.1 and later take the nearest `pyproject.toml` for one and earlier versions don't, so a fixture of a conftest above it is neither typed nor reported
- a fixture's own requests: pytest looks them up from the test that uses the fixture, so a fixture's parameter takes what the tests that may use it are given: a `conftest.py` fixture may request a fixture only a test module below it declares, and one a test module or class overrides for its own tests gives the parameter both types. a test that doesn't use the fixture doesn't count, and a name a test that may use it parametrizes directly, by a mark or a `pytest_generate_tests` hook, leaves the parameter untyped. a request no such test is given is reported only when no module whose tests may ask for the fixture could give them the name: a module below the `conftest.py`'s directory, a test module itself for its own fixtures, a class that inherits a class's fixture, or a module that holds the fixture by importing it. a plugin's fixture serves every session that registers the plugin. one of the project's own is typed by what the project's tests give it, and a request they don't answer, or one asking for the fixture it overrides, is neither typed nor reported. an installed plugin's body isn't checked, so its requests resolve from where it's declared
- fixture name overrides: `@pytest.fixture(name="custom_name")`
- what may be a fixture: from pytest 8.4 an attribute is a fixture only when its value is exactly the object `pytest.fixture` makes, so a binding whose type rules that out, such as a class, a type alias, a number or what a function annotated to return something else returns, holds none. a request for its name is reported, and it doesn't stop a misspelt `parametrize` name from being reported. earlier versions take any object that carries a fixture marker attribute, which can be given to most objects at runtime, so there a binding the checker doesn't read as a fixture's declaration or a plain function, class, constant or module may hold one. the version is the `version_tuple` pytest's `_pytest._version` records; a pre-release of 8.4.0, or a version that can't be read, counts as an earlier one

### test parametrization

- `@pytest.mark.parametrize` checks arity and can validate literal parameter values
- a name a `parametrize` mark passes must be one the test uses, as pytest checks it: one it asks the fixtures for, one its `usefixtures` marks, the configuration's `usefixtures` option or an autouse fixture serving it gives, one a `pytest_generate_tests` hook adds to `metafunc.fixturenames`, or one that the fixtures of any of these ask for in turn. a name it doesn't use is reported only when every name it may use is read. a binding that may hold an autouse fixture the checker doesn't read, a `pytest_pycollect_makeitem` hook of a plugin or `conftest.py` other than pytest's and anyio's, a hook that adds a name it doesn't spell, or a decorator other than a mark, `staticmethod`, `classmethod` or `mock.patch` leaves it unreported. which bindings may hold a fixture depends on pytest's version, see below
- a name parametrized with `indirect=True`, or listed in `indirect=[...]`, goes to the fixture of that name as `request.param`, so the test receives that fixture's value and the parameter takes its type. pytest iterates a string `indirect` too, so `indirect="ab"` passes `a` and `b`. a name with no such fixture is reported. an `indirect` that isn't a literal `bool`, string, or list or tuple of names leaves the parameter untyped
- basedpython enum variants work as parametrize values

### transpilation compatibility

- fixture functions written in `.by` work correctly: decorators survive, parameter names survive, type injection works at runtime
- `yield` fixtures transpose correctly
- `?:` and other basedpython features work inside test bodies and fixtures
- under `by run pytest`, every line of a `.by` test module or `conftest` runs as that line of the `.by` — its top level, class bodies, comprehensions and lambdas as much as its tests — with pytest's assertion rewriting intact, so a failure is reported, and a debugger stops at a breakpoint, at the line as written

## limitations and workarounds

### plugins that cannot be read

any fixture may come from a plugin that can't be read: one whose entry point names a compiled module, one named by a `pytest_plugins` that is computed or changed, one that makes a fixture by other means than pytest's decorator, or one whose `pytest_generate_tests` hook hands `metafunc` itself to other code. a parameter no other fixture satisfies is then neither reported as unknown nor typed. the same goes for a plugin blocked in native toml configuration, which only pytest 9 and later reads

### decorators that may change the signature

pytest reads the parameters of the function a decorator gives back. a decorator whose type says it gives back the function it's applied to, such as `def passthrough(f): return f` or one typed `(F) -> F`, leaves them as they are, and so do marks and `mock.patch`. under any other decorator, such as hypothesis' `given` or one built on `functools.wraps`, no parameter of the test is resolved, reported or typed. neither is one under a decorator applied above a patch, which gives back a function of its own

a `pytest_generate_tests` hook that only calls `metafunc.parametrize` with names it spells, and reads nothing else of `metafunc` than `fixturenames`, `definition` and `config`, leaves just those names unreported, and a name it parametrizes with `indirect=True` still needs a fixture. what a hook writes through `metafunc.definition` or `metafunc.config`, which through private api can add fixtures, is ignored by design. a fixture whose name is an f-string, such as `name=f"_{scope}_runner"`, leaves unreported only the names its literal text matches

a binding that may hold a fixture of any name, such as a fixture whose decorator's `name` isn't literal text or what a call returns, leaves every name its module doesn't otherwise provide unreported, in a test module or `conftest.py` as in a plugin. a test function the checker collects from a module's top level is taken to be a test, not a fixture, whatever its decorators, while a test method under a decorator that may make a fixture of it leaves its class's unanswered requests unreported

a fixture declared inside a function of a plugin, a test module or a `conftest.py` may be bound to it later, as pytest-asyncio binds its `_{scope}_scoped_runner` fixtures through `globals()`. it leaves unreported the name its decorator gives it, the names its f-string name matches, or, when it's given no name or one that isn't literal text, any name, since pytest then names it by the attribute that holds it. what a module writes to its own namespace, through `globals()`, `vars()`, `setattr(sys.modules[__name__], ...)` or an attribute of one of its classes, leaves unreported the name it writes, or any name when that isn't literal text, and so do `exec`, and a module `__getattr__` with a `__dir__`. a write to a module from another module isn't read

a class whose base defines `__init_subclass__`, whose metaclass is neither `type` nor one of the standard library's, or whose body writes to `locals()` may be given fixtures of any name when it's made, so a request its hierarchy doesn't answer is left unreported. pytest reads a class's attributes from the class, so a descriptor's `__get__`, a `staticmethod` among them, decides what one holds

what the checker never reaches may still run: it reads `TYPE_CHECKING` as true, and the python version as the configured one, the earliest the tests may run on. a fixture declared only where `TYPE_CHECKING` is false, or on a branch for a later python version, leaves its name unreported. a branch for an earlier version never runs

the modules that may hold a fixture without declaring it, and so give its requests their names, are looked for in the project's first-party roots, leaving out virtual environments, which pytest doesn't collect from unless run with `--collect-in-virtualenv`

the tests pytest collects are looked for in the test modules of the same roots, leaving out too the directories the configuration's `norecursedirs` names, by default `build`, `dist`, `node_modules` and hidden ones, among others, and, where a root holds the configuration file, outside its `testpaths`. a value the checker can't see into, such as a `Test*` class's base that doesn't resolve or a `test*` attribute typed `Any`, holds only what it can't see, as `Any` does everywhere else: it's never taken to hold one of the project's tests, so it changes nothing for them. the tests of a class with such a base stay untyped

fixtures a plugin creates as it runs, as pytest-factoryboy's `register` does, can't be seen, and neither can a plugin registered with `pluginmanager.register`, so a parameter asking for one may be reported

**workaround:** annotate the parameter explicitly

### plugins chosen when pytest is run

the plugins a project's files choose are read from them, but `-p` on the command line and the `PYTEST_PLUGINS`, `PYTEST_ADDOPTS` and `PYTEST_DISABLE_PLUGIN_AUTOLOAD` environment variables belong to one run, so they aren't taken into account. the same goes for `--asyncio-mode` on the command line. the configuration is the one pytest finds for a test module named on the command line

pytest 9.2 applies an `-o asyncio_mode=...` in `addopts` to the configuration and earlier versions don't, so a mode such an override changes isn't known, and neither is the mode of native toml configuration, which only pytest 9 and later reads. async fixtures then stay untyped

### dynamic parametrize arguments

when parametrize uses dynamic values (not literal strings or values), the checker can't validate them. static arity and value checks only apply to literal arguments.

## required setup

pytest has inline type stubs, so there's no additional setup. just install pytest.

## examples

basic fixture:

```by
import pytest
from pathlib import Path

@pytest.fixture
def temp_file(tmp_path: Path) -> Path:
    file = tmp_path / "test.txt"
    file.write_text("hello")
    return file

def test_read_file(temp_file: Path) -> None:
    content = temp_file.read_text()
    assert content == "hello"
```

fixture with setup and teardown:

```by
@pytest.fixture
def database() -> Iterator[Database]:
    db = Database(":memory:")
    db.connect()
    yield db
    db.close()

def test_query(database: Database) -> None:
    result = database.query("SELECT 1")
    assert result is not None
```

parametrization:

```by
@pytest.mark.parametrize("x,y,expected", [
    (2, 3, 5),
    (0, 0, 0),
    (-1, 1, 0),
])
def test_add(x: int, y: int, expected: int) -> None:
    assert x + y == expected
```

conftest with multiple fixtures:

```by
# conftest.py
import pytest

@pytest.fixture
def api_client() -> ApiClient:
    return ApiClient(base_url="http://localhost:8000")

@pytest.fixture
def authenticated_client(api_client: ApiClient) -> ApiClient:
    api_client.authenticate("token")
    return api_client

# test_api.py
def test_list_users(authenticated_client: ApiClient) -> None:
    users = authenticated_client.get("/users")
    assert len(users) > 0
```

## collection conventions

basedpython recognizes the tests pytest collects by the configuration's `python_files`, `python_classes` and `python_functions`, read from `pytest.toml`, `pytest.ini`, `pyproject.toml`, `tox.ini` or `setup.cfg` as pytest reads them. by default:

- test files: `test_*.py` or `*_test.py`
- test functions: `test_*` at module scope
- test classes: `Test*` classes without an `__init__` or `__new__` of their own, and their `test_*` methods

the methods of a `unittest.TestCase` are collected by their `test` prefix whatever the configuration says, as unittest's loader names them. where pytest may use more than one configuration for a module, a name counts only when every one of them collects it. an `-o` in `addopts` that changes one of these options applies from pytest 9.2 only, so it leaves the module's tests unchecked, as does an `addopts` whose `-o` options can't be told apart from a plugin's

## running tests

`by run pytest` runs the tests where they are. a `.by` test module is collected as
the `.py` it transpiles to would be, its node id is its `.by` path, and pytest's cache
is the project's, so `--lf` works across runs:

```sh
by run pytest
by run pytest tests/test_calc.by::test_add
by run --coverage coverage.lcov pytest
```

a `conftest.by` holds fixtures as a `conftest.py` does, and a failure is reported at
the `.by` line. see [`by run`](../cli-reference.md#tests) for what it covers. `.by`
test files can also be run from a build, where their node ids are the transpiled
`.py` paths:

```sh
by build
pytest build/
```

## see also

- [pytest documentation](https://docs.pytest.org/)
- framework compatibility matrix in the [frameworks overview](index.md#basedpython-features-and-framework-compatibility)
