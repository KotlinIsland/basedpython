# pytest support

basedpython understands pytest's fixture system. a parameter pytest fills from a fixture is typed with what the fixture provides, what pytest passes each test it runs is checked against it, and tests using basedpython features work at runtime.

## a test is typed where it is written

a test's or a fixture's body is typed with what the place it's written in gives it: its module, the classes it's defined in, the `conftest.py` files above it and the plugins. pytest may run the same test somewhere else, under a subclass that overrides a fixture or in a module that imports it, and pass it something else there. that is checked, never inferred:

```by
# test_inherited.py
import pytest

class TestBase:
    @pytest.fixture
    def impl(self) -> int:
        return 1

    def test_impl(self, impl) -> None:
        ...  # `impl` is an `int` here, from `TestBase`

class TestStr(TestBase):
    @pytest.fixture
    def impl(self) -> str:
        return ""
```

```text
error[inconsistent-fixture-type]: `test_impl` is collected under `test_inherited.py::TestStr`, where `impl` provides `str`, but its body was typed with `int`
error[incompatible-method-override]: Invalid override of fixture `impl`: Provides `str`, where `TestBase.impl` provides `int`
```

so what a definition is typed with can be read off the definition and what is above it. where that place can't say what pytest passes a parameter, the parameter is left untyped, and a written type fills it: an annotation broad enough for every test pytest runs, here `impl: int | str`, which is then checked at each of them. see [untyped parameters, and how to type them](#untyped-parameters-and-how-to-type-them)

## what works

### fixtures and dependency injection

- fixture parameters resolve by name. only the parameters pytest asks the fixtures for are resolved: those it can pass by keyword that have no default. the receiver of a fixture method isn't one, unless a `staticmethod` holds it
- `mock.patch`: the parameters a `unittest.mock` patch decorator fills with the mocks it makes aren't fixtures, and the rest are resolved as usual. a patch given a `new` that may be `mock.DEFAULT` leaves the whole test unchecked
- an unannotated parameter takes the type of the fixture the place it's written in finds, so the body sees `int` rather than `Unknown` for a fixture returning `int` — no annotation needed just to get checking. an attribute assigned from such a parameter, as an autouse setup fixture's `self.db = db` does, holds the fixture's type wherever it's read
- the place a definition is written in:
    - a test sees its module and the classes it's written in, with their fixtures and marks, the conftests above it and the plugins
    - a fixture of a class, a test module or a `conftest.py` sees that scope and everything visible outward from it: the classes around it, the module, the conftests above it and the plugins. a fixture written outside a class doesn't see the class's fixtures, though the class's tests pass it them
    - a fixture of a module pytest reads as neither a test module nor a `conftest.py`, such as one test modules import fixtures from, sees the plugins' fixtures alone
- what a project fixture provides: its written return type, exactly, literal or not. one without a return annotation provides what an undeclared attribute assigned its value would declare, as the value may come from elsewhere where a test runs: `return "eu"` provides `str`, `return None` provides `None | Unknown`, `return (1, "a")` provides `tuple[int, str]` and a class provides `type[...]` of it. a number widens under the numeric model of the file the fixture is written in, so `return 1.5` provides `int | float` in a `.py` and `float` in a `.by`. write the return type, such as `-> Literal["eu"]`, where the literal is wanted. a fixture method takes no types from the method it overrides, unlike an unannotated method, which takes them: pytest never calls it through the attribute, so an override that writes no types provides what its own body returns, and its parameters take what the fixtures of their names provide
- yield fixtures: a fixture that yields provides what it yields, so `Iterator[T]` and `Generator[T, ...]` unwrap to `T`, and an unannotated one provides what it yields, promoted as a returned value is. one that returns an iterator without yielding provides the iterator, and one with a decorator below `@pytest.fixture` stays untyped, since that decorator decides what it returns, unless it's a `staticmethod` or a `classmethod` of a class, whose function pytest calls through it
- abstract fixtures: a fixture declared abstract, `@pytest.fixture @abstractmethod def db(self) -> Database` or `.by`'s `@pytest.fixture abstract def db(self) -> Database`, provides its written return type, so a base class can declare a fixture each test class overrides and its tests see `Database`. a test class that inherits it without overriding it is collected unless it's an `abc.ABC`, and pytest calls the abstract function there, whose trivial body returns `None`: each test set up with it is reported as `abstract-method-call`, naming where pytest collects it
- a fixture that provides `Never`, as a base fixture that raises `NotImplementedError` for each module to override does, gives no value, so a parameter it would fill where it's written is left untyped
- generic fixtures: nothing solves a fixture's own type variables when pytest calls it, so a fixture returning `list[T]` provides `list[Unknown]`, and one returning `T` leaves the parameter untyped. a fixture method of a generic class is read with the type arguments the class a test is collected under gives it, through that class's MRO: `Base.value -> T` provides `int` to the tests written in `TestInt(Base[int])`, the tests `TestInt` inherits are checked against it, and so is a fixture `TestInt` declares to override it. a base left unspecialized, `class TestRaw(Base)`, has its type parameters' defaults, and one without a default leaves the parameter untyped. the generic class's own tests and fixtures see its type parameters, not their defaults, as a subclass may give it others
- async fixtures: pytest itself doesn't run an `async def` fixture: pytest 9 fails a test that requests one, and an earlier pytest passes the test the coroutine itself. one provides what a plugin awaits from it, a coroutine's return or an async generator's first yield, promoted as a synchronous fixture's value is when it's unannotated, where that plugin is known to run it:
    - pytest-asyncio awaits every async fixture in auto mode (`asyncio_mode = "auto"` in the configuration, or `--asyncio-mode=auto` in its `addopts`), and in any mode the ones `@pytest_asyncio.fixture` declares
    - anyio's plugin, which httpx, starlette and FastAPI bring in, awaits an async fixture for a test whose fixtures include `anyio_backend`. pytest 9 fails any other test that requests the fixture, so there it provides what anyio awaits, with anyio's plugin registered alone or beside pytest-asyncio in strict mode. an earlier pytest passes any other test the coroutine, so there the fixture provides what it awaits only where pytest-asyncio awaits it for every test. anyio's plugin is recognised by the module pytest loads, not by the name of its entry point
    - with neither, the parameter stays untyped. a `pytest_fixture_setup` of a `conftest.py` or another plugin, a hook wrapper or not, changes nothing: pytest gives the test the value its own implementation caches on the fixture's definition, not what the hook returns
- `@pytest_asyncio.fixture` declares a fixture as `@pytest.fixture` does, `name=` included, whether or not pytest-asyncio is registered
- builtin fixtures: `tmp_path`, `monkeypatch`, `capsys`, `cache`, and every other fixture pytest's own plugins provide have their declared types
- plugin fixtures: the fixtures of installed plugins, such as pytest-django's `client` and `db` or pytest-mock's `mocker`, resolve, take the return types they declare and go to their definitions. one that declares none stays untyped, as an installed plugin's body isn't read. a plugin a `conftest.py` names in `pytest_plugins` counts too, and one disabled by `-p no:<name>` or `--disable-plugin-autoload` in the configuration's `addopts` doesn't
    - a module of the project that `pytest_plugins` names is read as a `conftest.py` is: an unannotated fixture of it provides what its body gives, and its fixtures see the plugins of the session, the module among them
    - a plugin's fixture asking for its own name is given the fixture of that name of a plugin registered before it, as the order `pytest_plugins` names them in says
    - pytest loads the entry points of installed plugins in an order nothing records, so a fixture two of them provide leaves an unannotated parameter untyped, and an annotated one is reported as `unverifiable-fixture-type`
- imported fixtures: a fixture a test module or `conftest.py` imports, by name or with a star import, is one it provides, under the name it's imported as unless its decorator names it. a star import leaves out the names that start with an underscore, as python does. a name imported from where it's bound to something that certainly isn't a fixture, such as a plain function, a class, a constant or a module, is reported, as pytest fails it. one that may hold a fixture, such as what a call returns, is neither typed nor reported
- test classes: the test methods of a collected `Test*` class are typed and checked like test functions. their requests resolve through the class, its bases and the classes it's nested in before the module, and a class's `parametrize` mark supplies its names to every method. `typing.final` and the modifiers of a `.by` class pass the methods nothing, and a class-level `mock.patch` or `patch.object` passes each method whose name starts with `test` its mocks, ahead of a method-level patch's. any other class decorator, or a `pytestmark` or `pytest_generate_tests` of the class that may parametrize anything, leaves the names it may supply unreported
- abstract test classes: pytest leaves out a class `inspect.isabstract` calls abstract, one whose metaclass is `ABCMeta` and that still has an abstract member, read as `ABCMeta` reads each member's `__isabstractmethod__`: through `classmethod`, `staticmethod`, `property` accessors, marks, `@pytest.fixture` and `functools.wraps`, while a `functools.cached_property` has none. `@abstractmethod` without `ABCMeta` makes no class abstract, and `.by`'s `abstract class` gives the class no `ABCMeta`, so pytest collects a test class written so. a class whose abstractness can't be told, such as one whose `__abstractmethods__` is written after it is made, may or may not be collected
- test methods a class pytest doesn't collect holds: pytest collects the test methods a collected class inherits from a class it doesn't collect, such as a mixin, an abstract base or one whose name isn't one pytest collects. such a method isn't a test where it's written, since the classes that inherit it may be anywhere in the project, so its parameters are typed as any function's and left untyped. a class whose MRO declares a fixture is test code though: its methods pytest would collect by their names are tests where they're written and see the fixtures there, generic or not. so a shared base that declares the fixtures its tests use, abstract ones included, has its tests typed
- tests collected more than once: pytest collects a test method again under every `Test*` class that inherits it, and a test function or class again in every test module that holds it, by importing it, through a class `type(...)` makes from it, or otherwise. the body is typed where it's written, and what each of those places passes it is checked, as `inconsistent-fixture-type`. a class a `type[...]` holds may be any subclass, whose attributes may give its tests any fixture, so what they're passed there can't be verified. a request no fixture answers under one of them is reported, naming the node pytest collects the failing test under as pytest does, by the module's path and the names it finds the classes by, such as `test_picking.py::TestPick`, and a `parametrize` mark's name is checked against what any of them uses. a request is never reported under a node pytest only may collect the test under, as when:
    - the binding that holds it there is reached on some paths only or may hold something else
    - the run may leave the module out, by a `collect_ignore` or `collect_ignore_glob` of a `conftest.py`, an `--ignore` or `--ignore-glob` in `addopts`, a `pytest_ignore_collect` hook, a `conftest.py` whose import may skip, or what of these can't be read
    - a collection hook may mark, deselect or remove the tests it sees: a `pytest_collectstart`, `pytest_make_collect_report`, `pytest_collectreport` or `pytest_itemcollected` of a `conftest.py` that applies to it, or a `pytest_collection`, `pytest_collection_modifyitems` or `pytest_collection_finish` of any `conftest.py` the session loads, of a plugin other than pytest's own, or of a plugin one of these hooks registers with the plugin manager, as its body may by writing to an attribute or item, calling a method of a `list` other than one its module makes for itself, calling a function whose body may, or making a call that can't be read, and a `pytest_make_collect_report` that may return a report of its own. a function whose name starts with `pytest_` counts as the hook its `hookimpl(specname=...)` names
        - sorting or shuffling the tests keeps them all, as do anyio's `pytest_collection_finish`, which replaces an `anyio`-marked coroutine test with a copy for each backend, pytest-randomly's `pytest_collection_modifyitems` and the report pytest-html registers, and a `pytest_collection` that only returns a value leaves collecting to the process that does it, as pytest-xdist's does
        - pytest-django's `pytest_collectstart` and `pytest_itemcollected` turn the tags `django.test.tag` gives a django test class or its methods into marks, which may be any, so of those two only pytest-django's leave just the tests of a class that may derive from `django.test.SimpleTestCase`, such as one whose bases aren't known, collected maybe
    - a `pytest_configure` may write the options pytest selects tests by, such as `config.option.markexpr`, or an attribute pytest's `Config` has, such as `config.option` itself. an attribute a plugin gives the configuration, such as pytest-timeout's `config._env_timeout`, or an option a plugin adds, changes no test pytest selects
    - `addopts` may deselect it, by a `--deselect` its node id starts with, a `-m` expression its marks may not match, or any `-k` expression
    - it may be skipped: a `skip` mark, a `skipif` mark whose condition may hold, an `xfail` mark that may not run it, marks on every one of its parameter sets, or a `pytest.skip`, `pytest.importorskip`, `pytest.fail`, `pytest.exit`, `raise` or import of a project module that may itself skip, or of a package it's in, that its module's import may run, as may the import of a package the test module is in
    - the run may not look in the module, as `testpaths` or the paths `addopts` gives may leave it out
    - it's an async generator function pytest-asyncio may give an `asyncio` mark, as its auto mode does every one, since pytest-asyncio has pytest not run such a test
    - a condition is read as it is at runtime, where `TYPE_CHECKING` is false and the python version and platform may be any the configuration allows, and otherwise by its type, so one that's always false, such as a comparison of `sys.version_info` that never holds, has its mark do nothing; a string condition, which pytest evaluates, is read only where it's a constant, and a `condition=` given alongside positional conditions is read alone, as pytest does. a module's `pytest.skip` is read through what its names resolve to, so a method of that name isn't one, and a call in a branch that never runs at runtime isn't either. a fixture that may call `pytest.skip`, and a hook that runs as a test is set up, such as `pytest_runtest_setup`, that may, don't stop a request no fixture answers from being reported, as code after any call that may raise is still checked
- a fixture's own requests: pytest looks them up from each test that uses the fixture, so a `conftest.py` fixture may request a fixture only a test module below it declares. its parameter is then left untyped where the fixture is written, and what each test passes it is checked. such a request is reported as unknown only when no module whose tests may ask for the fixture could give them the name: a module below the `conftest.py`'s directory, a test module itself for its own fixtures, a class that inherits a class's fixture, or a module that holds the fixture by importing it
- `request.getfixturevalue("db")`, called on the `request` pytest gives a test or a fixture, returns what a parameter `db` would take there: what the fixture of that name provides, or a directly parametrized name's values. pytest refuses to set a fixture declared with `params` up for a test that doesn't ask for it before it runs, which is reported as `unknown-fixture`, and a request a fixture may make while an overriding fixture of that name is still being set up, which pytest gives the overridden one, or that takes part in a cycle, is left untyped. a name that isn't written as a string, or a `getfixturevalue` called on a `request` a helper is handed, is neither typed nor reported, and calling `getfixturevalue` for its side effect isn't an unused return value. a call that finds no fixture is reported only where its `FixtureLookupError` certainly fails the test: the call runs whenever the function runs on past what comes before it, in no `try` or `with`, and the test may not be marked `xfail`
- `request`: a test that asks for `request` may set up any fixture it sees through `request.getfixturevalue`, so each fixture it sees is checked as one set up for it
- `usefixtures`: a name pytest finds no fixture of in a `usefixtures` mark is reported as `unknown-fixture` wherever a parameter of that name would be, unless the test may be marked `xfail` or its marks may come from something besides the marks written on it, such as a decorator or a module that applies a `parametrize` mark to it
- fixture shadowing: fixtures in the current module take precedence over conftest, and both over plugins. a name a module or conftest assigns, or imports from something that isn't a fixture, is not looked up in plugins. a name parametrized directly, by a mark, a `pytestmark` or a `pytest_generate_tests` hook of the module, a class, a conftest or a plugin, shadows every fixture of its name, as pytest gives it a fixture of its own
- conftests: a `conftest.by` holds fixtures as a `conftest.py` does. pytest loads no conftest above the directory of its configuration file, so neither is looked up. without a configuration file, pytest 8.1 and later take the nearest `pyproject.toml` for one and earlier versions don't, so a fixture of a conftest above it is neither typed nor reported. `--noconftest` in `addopts` loads no conftest, and `--confcutdir` moves the directory above which none is loaded, as pytest reads them
- fixture name overrides: `@pytest.fixture(name="custom_name")`
- what may be a fixture: from pytest 8.4 an attribute is a fixture only when its value is exactly the object `pytest.fixture` makes, so a binding whose type rules that out, such as a class, a type alias, a number or what a function annotated to return something else returns, holds none. a request for its name is reported, and it doesn't stop a misspelt `parametrize` name from being reported. earlier versions take any object that carries a fixture marker attribute, which can be given to most objects at runtime, so there a binding the checker doesn't read as a fixture's declaration or a plain function, class, constant or module may hold one. a value typed as a particular module, as `yaml = pytest.importorskip("yaml")` or `importlib.import_module("yaml")` is where `yaml` resolves, holds none unless that module may carry the attribute pytest reads the marker from, `_pytestfixturefunction`, through what its own code binds or writes to its namespace, a module `__getattr__` or a class assigned to its `__class__`, as a write from a module that imports it, `helper._pytestfixturefunction = ...`, isn't read, while a value typed `ModuleType`, as `sys.modules["yaml"]` is, may hold one. pytest's own modules, the `_pytest` and `pytest` packages as the `RECORD` of the installed pytest distribution lists them, are assumed to hold exactly the fixtures they declare, in any version: before 8.4 the values they bind, such as the keys of pytest's stash, would otherwise each be read as a fixture of any name. a package of that name that pytest's distribution didn't install is read as any other. the version is the `version_tuple` pytest's `_pytest._version` records; a pre-release of 8.4.0, or a version that can't be read, counts as an earlier one

### in an editor

- go to definition, find references and hover follow pytest's lookup: a parameter goes to the fixture pytest gives it, and one pytest doesn't ask a fixture for goes to none. a fixture's name in a string that a test collected under several classes asks for goes to each one's fixture, and hovering it shows each one's type and docs. hover and inlay hints inside a body show the types the body is typed with
- a fixture's name written in a string is followed as a parameter of that name is: go to definition, hover and find references work from a `usefixtures` mark's string, from a `request.getfixturevalue` call's on the `request` pytest gives a test or a fixture, and from a name a `parametrize` mark passes to a fixture with `indirect`
- find references on a fixture lists where it is asked for, by every name it is registered under, a `name=` among them: each parameter naming it, and each string naming it in a `usefixtures` mark or a `request.getfixturevalue` call made on the `request` pytest gives a test or a fixture, in a lambda or a function nested in it too. a class's mark asks for the fixture each test the class collects is given, one it inherits included, and a name a `parametrize` mark passes directly asks for no fixture. what reads a parameter in the test's body reads the test's own local, and is listed from that parameter rather than from the fixture
- above each test it collects, an editor shows the autouse fixtures pytest sets up for it, those of the test's classes, its module, its conftests and its plugins, `autouse: freeze_time, reset_cache · 1 from pytest-django`. the project's own are named, in the order pytest's `--setup-plan` lists them under `fixtures used`, a module of the project that `pytest_plugins` or `-p` names among them. an installed plugin's are counted after them, by the distribution that installed it, as `pip` and `pytest -VV` spell it, in the order of those names, or by the module that declares them, as `pytest --fixtures` names it, where the install records no files. one whose name starts with `_`, which `pytest --fixtures` hides, isn't counted. clicking it goes to every fixture it names or counts. pytest autouses a name rather than a fixture, so a fixture of the same name nearer the test, autouse or not, is the one it sets up and the one shown, and a fixture that asks for its own name sets up the one it overrides too. a name the test asks the fixtures for is in its signature already, so it's left out, and so is one a `parametrize` mark passes it directly, which pytest sets up no fixture for, while a parameter with a default asks for nothing, so the name it spells is still autoused, and a test with no autouse fixtures to show, or whose autouse fixtures can't be known, has no lens. the setup functions pytest wraps in fixtures of its own, such as a module's `setup_module` or a `unittest.TestCase`'s `setUpClass`, aren't shown
- renaming a fixture renames every request that finds it: each parameter asking for it, with that parameter's uses in the body, and each string naming it in a `usefixtures` mark or a `request.getfixturevalue` call. the rename can start at the fixture's `def`, at any of those requests, or at the string of a `name=`, which is what a fixture with one is renamed by, leaving its function's name as it is. a rename that would change what any request is given is refused, saying why: a new name a test that sees the fixture already finds another fixture by, or that a test seeing it asks for, a fixture that overrides another of its name or is overridden by one, or that asks for its own name, a name a `parametrize` mark passes to the fixture with `indirect`, a request whose fixture can't be told, a request in the project that may ask for either name but whose name isn't written as one string, `request.getfixturevalue(name)`, or whose tests can't be told, such as a `getfixturevalue` call in a helper any test may call, a function asking for the fixture that already has the new name, as another parameter or a name its body binds or reads, and a fixture declared outside the project. renaming a parameter that asks for pytest's `request`, or for a fixture that can't be told, is refused too, since the new name would ask for something else
- an editor shows the fixture's type after an unannotated parameter pytest fills from it, `def test_write(tmp_path: Path)`, and the type of the values after one a `parametrize` mark passes, `@pytest.mark.parametrize("input_num", [2, 3])` then `def test_square(input_num: Literal[2, 3])`, under the `fixtureParameterTypes` inlay hint setting. a parameter with a default, or one that can only be passed by position, is passed no argument and has no hint
- completion offers the fixtures a test or a fixture may ask for while one of its parameters is named, each with the type the parameter takes from it and the fixture's docstring, and so do the strings pytest reads a fixture's name from: a `usefixtures` mark's, a `request.getfixturevalue` call's and the names of a `parametrize` mark that passes them to the fixtures with `indirect`, where only the fixtures the test uses are offered. of two fixtures of the same name the nearer one's type is shown, and only for a parameter pytest asks the fixtures for. a test's parameter is offered the names its `parametrize` marks pass it directly too, with the type of their values, and the names of a `parametrize` mark that passes them to the test complete to the test's parameters, other than `request` and a name another `parametrize` mark of the test passes, which pytest refuses. a name a mark passes that isn't an identifier isn't offered as a parameter. a name the signature or the mark already gives isn't offered again

### checking what pytest passes

- `invalid-fixture-type`: an annotated parameter is checked against what the place it's written in gives it: what the fixture of its name provides, `` Fixture `returned` provides `int`, but the parameter is annotated `str` ``, or each value the test's own `parametrize` marks pass it (see [test parametrization](#test-parametrization)). that value is checked where some test pytest runs passes it, or where no test whose setup can be read reaches the parameter, so a fixture's parameter annotated with what every test that uses the fixture passes it is accepted, though the place it's written in gives something else
- `inconsistent-fixture-type`: every test pytest runs is set up as pytest sets it up wherever it's collected, under a subclass that overrides a fixture or gives it a `parametrize` mark, in a module that imports it, or in a module whose tests use a fixture of a module a `pytest_plugins` names, requesting the fixtures in pytest's order. what each parameter of the test, and of every fixture set up for it, is passed there is checked against the type its body was typed with, annotated or not, and a value that type doesn't admit is reported at the parameter, naming where pytest collects the test: `` `test_impl` is collected under `test_inherited.py::TestStr`, where `impl` provides `str`, but its body was typed with `int` ``, or for a fixture, `` Fixture `client` is set up for `test_client` collected under `overridden/test_overridden.py`, where `backend` provides `str`, but its body was typed with `int` ``
    - pytest's order: a fixture that asks for its own name is passed the one it overrides, a fixture it asks for afterwards that asks for the name in turn is passed the overridden one too, and a name a `parametrize` mark passes directly is passed the mark's values in every fixture that asks for it, not only in the test
    - `request.param`: each test a fixture is set up for passes it what that test parametrizes the name with: the values of a `parametrize` mark that passes the name indirectly, or else the `params` of the nearest fixture of the name that declares any, stepping past each one that asks for the fixture it overrides. a value its type doesn't admit is reported where the fixture first reads `request.param`
    - `request.getfixturevalue("db")` gives what the test's setup gives `db` when the call is made, and a value its type doesn't admit is reported at the first call naming it
    - a value of a gradual type isn't checked. a binding of a dynamic value, such as `db = json.loads(...).get("db")`, may hold a fixture of any name, so where it may it passes a value a parameter of any type admits, beside the fixtures behind it, which are checked as any other: `` where `db` provides `Unknown | str` ``
- `unverifiable-fixture-type` (a warning): where what pytest passes a parameter of a test it runs, or of a fixture set up for it, may come from something the checker can't read, it can't be checked against the type the body was typed with. such a parameter is reported, naming the source. a fixture's `request.param` and a `getfixturevalue` call are reported the same way where what a test parametrizes the name with, or what gives it the name, can't be read, such as `params` that aren't written out as a list or tuple. a parameter of a gradual type, one the place it's written in gives no type or one whose type includes `Any`, isn't reported. annotate the parameter with the type every source passes it, or with `Any` where that isn't known. the sources:
    - a `parametrize` mark whose values aren't all read, such as one a variable holds or one with a value holding a lambda, or a mark of a `pytestmark` that isn't read
    - a decorator of the test that isn't a mark, which may apply a mark passing the name
    - a `pytest_generate_tests` hook that may parametrize the name
    - a fixture registered in a loop or through `globals()`
    - a `mock.patch` of a subclass, which patches the test methods it inherits
    - a `pytest_pyfunc_call` hook of a `conftest.py` or a plugin that isn't a wrapper, which calls the test in pytest's place with whatever arguments it gives it
    - a class a `type[...]` holds, which may be any subclass
    - a plugin that can't be read, or two installed plugins providing the fixture, whose load order isn't recorded
- `incompatible-method-override`: a fixture method that overrides a fixture of the same name in a base class is checked by what it provides, since a test written against the base's fixture is passed the override's value: `Base.db -> Database` overridden by `TestSub.db -> Other` is reported at the override. only the values are compared, whichever pytest version declares `fixture`: a parameter the override adds is one pytest fills, and a fixture method declared under another `name=` takes the place of the base's fixture in the class, so a test asking for the base's name finds no fixture there, which `unknown-fixture` reports
- `abstract-method-call`: a test pytest sets up with a fixture that is an abstract method with a trivial body, which pytest calls in a test class that isn't an `abc.ABC`, naming where pytest collects it
- the ways a fixture's use fails every test that makes it are reported where they're written:
    - `fixture-scope-mismatch`: a fixture requests a fixture of a narrower scope, such as a `session` fixture requesting `tmp_path`, which pytest fails with a `ScopeMismatch`. the request is resolved as pytest resolves it for each test that may use the fixture, overrides included, and reported only where it meets a narrower fixture for all of them, whether or not a test uses the fixture, as a function nothing calls is checked: it fails whenever a test comes to use it. a scope is read where its type is a single scope name, so a callable scope, or one typed `str`, leaves the request unreported, and so does a fixture a `parametrize` mark passes a parameter indirectly, whose `scope` may narrow it
    - `cyclic-fixture-dependency`: fixtures whose requests lead back to the fixture that made the first one, which pytest fails with a recursive dependency error. every request on the cycle is reported, for every module whose tests may use the fixture, but not a request that only leads into one. a fixture that requests its own name asks for the fixture of that name further out, which it overrides, and is a cycle only with none there, as `unknown-fixture` decides a fixture is missing. a fixture no test uses is checked too
    - `missing-request-param`: `request.param` read in a test, which pytest never passes a parameter, or in a fixture that declares no `params` and that no `parametrize` mark passes a parameter with `indirect`. a fixture any mark passes one to isn't reported, though a test that uses it without passing one fails, and a read is reported only where it certainly runs, as a failing `getfixturevalue` call is, in a test pytest may neither skip nor expect to fail, or a fixture no such test may use
    - `direct-fixture-call`: a call of a name that certainly holds a fixture, which fails the test whenever it runs, with an exception `except Exception` doesn't catch. it's reported where it certainly runs, as a `request.param` read is: in a test or a fixture, outside any `try` and any `with`, and not in a test pytest may skip or expect to fail. the fixture is named by the name pytest finds it under, a `name=` among them. a name that may hold anything else where it's called isn't reported, and neither is a fixture named without being called

### untyped parameters, and how to type them

a parameter is left untyped where the place it's written in can't say what pytest passes it. it takes any value, so nothing is reported for it. write a type to fill it: annotate the parameter with what every test pytest runs passes it, which is then checked at each of them, or declare the fixture where the definition sees it. this happens for:

- a `conftest.py` fixture asking for a fixture that each directory below it declares for itself
- a test method of a class pytest doesn't collect, such as a mixin or an abstract base, unless the class declares a fixture
- a test of a module pytest doesn't look in, such as one outside `testpaths`, which pytest collects only where a test module holds it, asking for a fixture only that test module declares
- a test of a module pytest doesn't collect, such as a module of shared tests that test modules bring in with `from helpers import *`
- a fixture of a module pytest reads as neither a test module nor a `conftest.py`, asking for anything but a plugin's fixture
- a fixture asking for a name whose fixture overrides another and asks, itself or through what it asks for, for the requesting fixture, as `helper(db)` beside `db(db, helper)`: pytest gives `helper` the overridden `db` when the override asks for it, but the override itself when a test asks for `helper` first
- a fixture that provides `Never`
- `request.param` of a fixture with no `params` along its chain, which only marks passing its name indirectly feed, or of one a `pytest_generate_tests` hook of its module or of a `conftest.py` above it may parametrize. it's left as pytest declares it, and an annotated local, `name: str = request.param`, gives it a type

`untyped-fixture-request`, which is off by default, reports a parameter left without an annotation where the function is a test only away from where it's written, a mixin's method or a shared module's test, naming the type pytest passes it where that's known:

```text
warning[untyped-fixture-request]: `test_roundtrip` is not known to be a test where it is written, so `backend` is not typed with what pytest passes it
info: annotate `backend` with `str`, what pytest passes it, to check the body against it
```

turn it on with `untyped-fixture-request = "warn"` under `[tool.ty.rules]`

### test parametrization

- an unannotated parameter a `parametrize` mark passes directly, by the test's own marks, its classes' marks and `pytestmark` or the module's `pytestmark`, takes the union of the types of the values the mark passes it: `@pytest.mark.parametrize("x, y", [(1, "a"), pytest.param(2.5, None)])` gives `x` the type `Literal[1] | float` and `y` `Literal["a"] | None`. a name parametrized directly shadows a fixture of its name, so the parameter takes the values' type. the values are those of the place the test is written in: a module that imports the test or its class with a `pytestmark` of its own, or a subclass with a `parametrize` mark of its own, doesn't change the type, and what it passes is checked as `inconsistent-fixture-type`
- each value is typed as the value of a binding of its own written where the mark is, `x = value`, rather than by what the mark's call expects of it: `{"k": 1}` is a `dict[str, int]`, `Decimal("1")` a `Decimal`, and a comprehension is what a binding of it is. a display or a constructor call that holds nothing, `[]` or `set()`, is a `list[Never]` or a `set[Never]` under the default `strict` preset, whose `sound-types` leaves an element type nothing solves as `Never`, as a fixture returning `[]` is typed (`list[Unknown]` without `sound-types`), so a test given `[[], [1]]` can't `append` to it. a value holding a lambda, anywhere in it, isn't read: the body of a lambda is typed once, with the parameter types the statement holding it gives it, here the mark's call, so it can't be typed as a binding of it would be
- the value sets are written out where the mark is applied, as a list or tuple display of displays or `pytest.param` calls, or are the elements of another iterable written there, which pytest iterates: a name takes the element type iterating it gives, so `parametrize("color", Color)` over an enum class gives `color` the type `Color` and `parametrize("x", make())` with `make() -> list[int]` gives `int`, and for several names an element that's a tuple of as many elements gives each name the type at its position
- nothing may change the test's marks or what pytest passes it: code of the module or class body that binds the test, or a `pytest_generate_tests` hook that may change the test's marks, through its item or through a `pytestmark` it reads, of the test's function, class or module or of any other object, or a namespace, or by handing the function, class or module to code that isn't read. a hook that only compares them or reads their other attributes changes none, and pytest-asyncio's, of release 1.4 or 1.5, at most gives a coroutine test an `asyncio` mark. a collection hook, such as a `pytest_collection_modifyitems` writing `item.callspec.params`, isn't read where the test is written, so it leaves the values typed. a mark a variable holds, which may be changed through it, an element of an iterable that may be a `ParameterSet`, as `[pytest.param(n) for n in ...]` gives, or that can't be unpacked into the names precisely, a mark given no value sets, which pytest skips, a value of a mark of one name that may be a `ParameterSet` held some other way, which pytest takes apart, an `indirect` that isn't read, and a parameter with a default or one that can only be passed by position, which pytest passes nothing, leave the parameter untyped. what a hook that runs as a test is set up or called, such as `pytest_pyfunc_call`, does to its arguments isn't read where the test is written, though a `pytest_pyfunc_call` that isn't a wrapper is reported as `unverifiable-fixture-type` where pytest runs the test
- an annotated parameter is checked against each value a `parametrize` mark of the place it's written in passes it directly, where all of them are read as above, even where a collection hook elsewhere in the project may change what other runs pass it: a value whose type the annotation doesn't accept is reported as `invalid-fixture-type` where it's written, `` `parametrize` passes `Literal["a"]` to `x`, which is annotated `int` ``. each value is checked as the value of an assignment to the annotation is, with the annotation as its context, so `[1, 2]` passed to a `list[float]` is accepted and `["s"]` is reported. a value of a gradual type isn't checked. where the values aren't all read, as with a mark a variable holds or a value holding a lambda, the parameter is reported as `unverifiable-fixture-type`
- a name a `parametrize` mark passes must be one the test uses, as pytest checks it: one it asks the fixtures for, one its `usefixtures` marks, the configuration's `usefixtures` option or an autouse fixture serving it gives, one a `pytest_generate_tests` hook adds to `metafunc.fixturenames`, or one that the fixtures of any of these ask for in turn. a name it doesn't use is reported only when every name it may use is read. a binding that may hold an autouse fixture the checker doesn't read, a `pytest_pycollect_makeitem` hook of a plugin or `conftest.py` other than pytest's, anyio's and pytest-asyncio's, which only replaces the items the others make, a hook that adds a name it doesn't spell, or a decorator other than a mark, `staticmethod`, `classmethod` or `mock.patch` leaves it unreported. which bindings may hold a fixture depends on pytest's version, see above
- whatever else pytest refuses of a `parametrize` mark as it collects the test is reported too, as `invalid-parametrize`, for the test's own marks and those of its classes and its module: a value set of other than as many values as there are names, or one that's no sequence, a name given twice, by one mark or by two, `request`, an `ids` list of other than as many ids as there are value sets, `pytest.HIDDEN_PARAM` hiding more than one set's id, an `indirect` list naming a name the mark doesn't pass, a `pytest.param` given a `usefixtures` mark, from pytest 8.4, and what the configuration refuses: two sets given one id under `strict_parametrization_ids`, a string value too long for an id under `parametrize_long_str_id_strategy = disallow`, and no value sets under `empty_parameter_set_mark = fail_at_collect`. each is read off values written out where the mark is applied, so a value code builds, or a mark a variable holds, leaves it unreported, and a `pytest_make_parametrize_id` hook leaves what the configuration refuses of ids unreported. nothing is reported where something may change the marks before pytest applies them: a `pytest_generate_tests` hook that may change the marks of `metafunc.definition`, which one that only reads a mark other than `parametrize` off it by name does not, or code of the module or class body that binds the test or its classes and gives them a mark beyond their decorators, or uses them in a way that may change their marks, nor for a test pytest may not collect, or may collect in its own way: one only some paths bind, one of a module whose import may skip, one a falsy `__test__` may leave out, a generator test, or one of a module a collection hook, a `pytest_pycollect_makemodule` or `pytest_pycollect_makeitem` hook or `-p no:python` may collect otherwise. a mark's error is reported once, at the mark, whichever tests it fails. a mark applied to a fixture, above or below `@pytest.fixture`, is reported as `marked-fixture` from pytest 9, which refuses it as the module is imported, while pytest 8 only warns, where importing the module certainly defines the fixture. pytest then collects none of the module's tests, or none of the class's, and an editor reading the tests from the text lists the error in their place
- a name parametrized with `indirect=True`, or listed in `indirect=[...]`, goes to the fixture of that name as `request.param`, so the test receives what that fixture provides and the parameter takes its type, an annotation it doesn't admit reported as `invalid-fixture-type`. pytest iterates a string `indirect` too, so `indirect="ab"` passes `a` and `b`. a name with no such fixture is reported. an `indirect` that isn't a literal `bool`, string, or list or tuple of names leaves the parameter untyped
- in a fixture, `request.param` takes the types of the `params` along its name's chain where the fixture is written: its own `params=[...]`, or for a fixture that overrides another of its name and asks for it, the overridden fixture's, as pytest gives the parametrization to the name. so `@pytest.fixture(params=["sqlite", "postgres"]) def backend(request): return request.param` reads `request.param` as `Literal["sqlite", "postgres"]`, and provides `str` to `test_backend(backend)`, the promoted type. the values the tests' marks pass it indirectly don't change that type: what each test passes is checked as `inconsistent-fixture-type`. a fixture with no `params` along its chain, or one a `pytest_generate_tests` hook of its module or of a `conftest.py` above it may parametrize, leaves `request.param` as pytest declares it
- an editor names each value of a `parametrize` mark's parameter sets with the name the mark passes it by, `[(input_num=1, expected=2), pytest.param(input_num=3, expected=6, id="three")]`, under the `parametrizeArgumentNames` inlay hint setting, in place of the `argnames=` and `argvalues=` the mark's call would otherwise show. the values of a tuple or list display and the positional values of a `pytest.param` are named, wherever the mark is written: a test's or a class's decorator, a `pytestmark` or a variable. an unpacked value takes as many names as its type says it holds values, and the values after one whose length isn't known, or past the last name, aren't named. a mark of one name written as a string passes each set whole, so its values aren't named, and neither are those of a string of one name ending in a comma, which pytest 9.1 and later unpack and earlier versions pass whole
- basedpython enum variants work as parametrize values

### marks

- completion after `pytest.mark.`, or `mark.` imported from `pytest`, offers the markers a run of the module registers, alongside the attributes pytest's `MarkGenerator` has: pytest's own, read off its installed plugins, the lines of the `markers` option of the configuration the run finds, `[tool.pytest.ini_options]` and native `[tool.pytest]` of a `pyproject.toml`, a `pytest.toml`, a `pytest.ini`, a `tox.ini` or a `setup.cfg`, from pytest 9.1 with an `-o markers=...` of `addopts` in their place, and those the plugins and the `conftest.py` files the run loads register with `config.addinivalue_line("markers", ...)` from any of their hooks, each with its line as `pytest --markers` lists it. hovering a mark's name shows that line, and go to definition goes to the line of the configuration or the `addinivalue_line` call that registers it, as well as to what `MarkGenerator` declares of it. a marker an `-o markers=...` registers has no line to go to
- a mark pytest refuses by its name as it imports a test module is reported as `unknown-mark`: under strict markers a mark no marker is registered for, which `--strict-markers` or `--strict` in `addopts` turn on before pytest 9.0, and the `strict_markers` option, or else `strict`, from 9.0, set by those flags or an `-o` of `addopts` from 9.1 only, a misspelling of `parametrize`, which pytest refuses whatever the options say, and a name that starts with `_`. the import fails, so pytest collects none of the module's tests, and an editor reading the tests from the text lists the error in their place. a mark is checked where importing the module certainly makes it from pytest's own `pytest.mark`: in a decorator, a parameter's default, a class's bases or an assignment at the top of the module or of a class body, outside any other statement, where no module pytest imports before it is configured, a plugin, a `conftest.py` or a package holding one, or a module of the project any of these imports, is the module or imports it, nor imports a module by a name only known as it runs or through an import that doesn't resolve. a marker any run may register counts, as a `conftest.py` of another directory does, which a run that collects that directory first loads before it imports the module. every use a hook makes of the configuration, the plugin manager or the parser is read, following it through the functions, methods and classes it is handed to and the hooks of a plugin it registers as an instance of a class it constructs, and no mark is reported for its name where one use can't be read: a bound `addinivalue_line` used as a value, the list `getini("markers")` returns, the configuration stored in an attribute, a container or a global, captured by a nested function, or handed to code with no source to read or that can't be told, a hook a plugin specifies, the plugins the plugin manager hands out, a plugin it registers that the hook doesn't construct or that the plugin manager loads by its name, a line or option name that isn't a literal, a plugin that can't be read, or a module of the project other than a `conftest.py` that names plugins in `pytest_plugins`. nor is one reported where code writes the private state of `pytest.mark`, such as `pytest.mark._markers`, or `addopts` gives `--confcutdir`, which may load a `conftest.py` above the configuration. before pytest 9.0 a hook that may write the options or the arguments of the command line, which strict markers are read from, leaves the module unreported. without strict markers pytest only warns, which isn't reported: a warning filter may make the warning an error, but whether one does depends on every change of the filters made before the import, which isn't read

### transpilation compatibility

- fixture functions written in `.by` work correctly: decorators survive, parameter names survive, type injection works at runtime
- `yield` fixtures transpose correctly
- `?:` and other basedpython features work inside test bodies and fixtures
- under `by run pytest`, every line of a `.by` test module or `conftest` runs as that line of the `.by` — its top level, class bodies, comprehensions and lambdas as much as its tests — with pytest's assertion rewriting intact, so a failure is reported, and a debugger stops at a breakpoint, at the line as written

## limitations and workarounds

### plugins that cannot be read

a plugin whose module doesn't resolve, whether one of pytest's core plugins, an entry point, a `-p` in `addopts` or a `pytest_plugins` names it, provides no fixture, as pytest fails to load it. one installed only as a compiled module, which the checker can't read without a stub, is the same. any fixture may come from a plugin that can't be read: one whose entry point names an object other than a module or one of its classes, one named by a `pytest_plugins` that is computed or changed, one that makes a fixture by other means than pytest's decorator, or one whose `pytest_generate_tests` hook hands `metafunc` itself to other code. a parameter no other fixture satisfies is then neither reported as unknown nor typed, and an annotated one is reported as `unverifiable-fixture-type`. the same goes for a plugin blocked in native toml configuration, which only pytest 9 and later reads

### decorators that may change the signature

pytest reads the parameters of the function a decorator gives back. a decorator whose type says it gives back the function it's applied to, such as `def passthrough(f): return f` or one typed `(F) -> F`, leaves them as they are, and so do marks and `mock.patch`. under any other decorator, such as hypothesis' `given` or one built on `functools.wraps`, no parameter of the test is resolved, reported or typed. neither is one under a decorator applied above a patch, which gives back a function of its own. a decorator that isn't a mark may still apply a `parametrize` mark in its body, so under `passthrough` a parameter the place it's written in gives a type is reported as `unverifiable-fixture-type`, naming the decorator

a `pytest_generate_tests` hook that only calls `metafunc.parametrize` with names it spells, and reads nothing else of `metafunc` than `fixturenames`, `definition` and `config`, leaves just those names unreported, and a name it parametrizes with `indirect=True` still needs a fixture. what a hook writes through `metafunc.definition` or `metafunc.config`, which through private api can add fixtures, is ignored by design. a fixture whose name is an f-string, such as `name=f"_{scope}_runner"`, leaves unreported only the names its literal text matches

a binding that may hold a fixture of any name, such as a fixture whose decorator's `name` isn't literal text, what a call returns, or a value typed `Any`, leaves every name its module or class doesn't otherwise provide unreported and untyped, in a test module or `conftest.py` as in a plugin. editor completion offers only the fixtures that are found, never a name such a binding may hold. an import that doesn't resolve binds no fixture: pytest fails to import the module that makes it, so a name it binds, by name or with a star import, from a module that doesn't resolve, or from one that provides nothing of that name, by a binding, a submodule, a module `__getattr__` or a write to its own namespace, holds none, nor a hook. a statement that reads such a name before anything else, such as `random = Factory.instance`, `made = make_fixture()` or a decorator made of it, fails before it binds anything, so it holds none either, while a fallback bound where the import fails is read as any other binding. a dependency missing from the environment the checker reads, or installed only as a compiled module without a stub, then has its fixtures reported as unknown; where that's wrong, disable `unknown-fixture`. the fixtures that are found keep their types. whether a binding may hold a fixture is read off its type, a test's own as much as any other, so a test function under a decorator that may make a fixture of it, at a module's top level as in a class, leaves the unanswered requests of its scope unreported

a fixture declared inside a function of a plugin, a test module or a `conftest.py` may be bound to it later, as pytest-asyncio binds its `_{scope}_scoped_runner` fixtures through `globals()`. it leaves unreported the name its decorator gives it, the names its f-string name matches, or, when it's given no name or one that isn't literal text, any name, since pytest then names it by the attribute that holds it. what a module writes to its own namespace, through `globals()`, `vars()`, `setattr(sys.modules[__name__], ...)` or an attribute of one of its classes, leaves unreported the name it writes, or any name when that isn't literal text; a fixture the module's own scope writes under a literal name outside any compound statement, `globals()["written"] = declared`, where nothing else binds, writes or deletes that name, is found under that name with its type, and so do `exec`, and a module `__getattr__` with a `__dir__`. these are the builtins: a `globals`, `vars`, `setattr`, `exec` or `eval` the module binds itself writes nothing to its namespace. a write to a module from another module isn't read

a class whose base defines `__init_subclass__`, whose metaclass is neither `type` nor one of the standard library's, or whose body writes to `locals()` may be given fixtures of any name when it's made, so a request its hierarchy doesn't answer is left unreported. pytest reads a class's attributes from the class, so a descriptor's `__get__`, a `staticmethod` among them, decides what one holds

what the checker never reaches may still run: it reads `TYPE_CHECKING` as true, and the python version as the configured one, the earliest the tests may run on. a fixture declared only where `TYPE_CHECKING` is false, or on a branch for a later python version, leaves its name unreported. a branch for an earlier version never runs

the tests pytest collects are looked for in the test modules of the project's first-party roots, leaving out virtual environments, which pytest doesn't collect from unless run with `--collect-in-virtualenv`, the directories the configuration's `norecursedirs` names, by default `build`, `dist`, `node_modules` and hidden ones, among others, and what the configuration's `testpaths`, read from the configuration file's directory, doesn't reach: a directory or file it names, or what a `glob` pattern of it matches. paths `addopts` gives take its place, a node id naming only the tests whose ids start with it, and an argument that follows an option a plugin declares in its `pytest_addoption` is that option's value or a path as the declaration's `action` and `nargs` say, so `--cov src` gives no path. an argument that may be the value of an option the checker can't read a declaration of, and names no path, is that option's, as pytest would refuse it as a path. an `-o` that overrides `testpaths` or `norecursedirs` applies from pytest 9.2 only, so a module only one of the values reaches is collected only maybe. only those test modules and the `conftest.py` files that apply to them may give a fixture's requests their names, or hold a fixture without declaring it: a module pytest doesn't collect holds no test that could ask. a value the checker can't see into, such as a `Test*` class's base that doesn't resolve or a `test*` attribute typed `Any`, holds only what it can't see, as `Any` does everywhere else: it's never taken to hold one of the project's tests, so it changes nothing for them. the tests of a class with such a base stay untyped

fixtures a plugin creates as it runs, as pytest-factoryboy's `register` does, can't be seen, so a parameter asking for one may be reported. a plugin a `conftest.py` or a plugin of the session registers with `pluginmanager.register` in one of its hooks, as `config.pluginmanager.register(Plugin())` in a `pytest_configure` does, is read by its class: a request of a name the class may provide a fixture under is neither typed nor reported, as where it stands among the other plugins isn't known, and a registered object whose class isn't known may provide any

a test whose value the checker can't identify as a function, such as what a `functools.wraps` wrapper typed with a `ParamSpec` gives back, isn't collected. a `parametrize` mark a decorator applies inside its own body, or a loop applies, isn't read for the names it passes, so under a decorator typed `(F) -> F` a name such a mark parametrizes is typed by the fixture of its name. a decorator that isn't a mark is followed to its source, the project's or an installed package's: one whose body may give a mark that may skip to what it's handed or what it returns, through any name that may hold either, such as a `wrapper.pytestmark` it writes, a mark decorating the `def wrapper` it returns or a function it hands its argument to, or returns what may be a mark, or one with no source to read, such as one a stub alone declares, has the test collected only maybe, and so does a use of what it's handed that isn't read and may write its attributes, such as `vars(f)[...] = ...`. a `functools.wraps` wrapper that marks nothing, a decorator of the standard library's such as `mock.patch`, or one that hands back what it's given leaves it certain, and `functools.partial(f, ...)` is read as `f`. a module or class body gives a test or class marks after binding it the same way, through any name that may hold it: `test_it = pytest.mark.skip(test_it)`, a `pytestmark` written to it, to an alias of it or in a loop over it, or a statement's own call it's handed to, which isn't read and may give any mark. the marks `-m` matches are all of these. a mark is `pytest.mark.<name>`, read by the type of `pytest.mark`, with the arguments every call made of it gives, `with_args` included. one a name or a module's attribute holds, such as `slow = pytest.mark.slow` or `marks.slow`, is read through the definitions of it that may run at runtime and reach the decorator, as any other value is, through imports, unpackings of tuple displays and, in a class body that may not have bound the name yet, the module's bindings as they are when the class statement runs; `skipif = pytest.mark.skipif` then `@skipif(cond)` gives the same mark as `@pytest.mark.skipif(cond)`. one held in a way that isn't read, one whose type may be a mark, or one held by definitions that pass different names, may parametrize any name and may skip. a `pytestmark` list that may be changed after it's made, through `append`, an item written or any other use of a name that holds it, through an attribute or item it's handed to, or through the namespace `globals()`, `vars()` or `locals()` gives, isn't read

**workaround:** annotate the parameter with the type every source passes it, or with `Any` where that isn't known. where a source can't be read, a precise annotation is reported as `unverifiable-fixture-type`

### plugins chosen when pytest is run

the plugins a project's files choose are read from them, but `-p` on the command line and the `PYTEST_PLUGINS`, `PYTEST_ADDOPTS` and `PYTEST_DISABLE_PLUGIN_AUTOLOAD` environment variables belong to one run, so they aren't taken into account. the same goes for `--asyncio-mode` on the command line. the configuration is the one pytest finds for a test module named on the command line

pytest 9.2 applies an `-o asyncio_mode=...` in `addopts` to the configuration and earlier versions don't, so a mode such an override changes isn't known, and neither is the mode of native toml configuration, which only pytest 9 and later reads. async fixtures then stay untyped

### dynamic parametrize arguments

a `parametrize` mark whose values aren't written where it's applied, such as a mark a variable holds, leaves an unannotated parameter untyped and has an annotated one reported as `unverifiable-fixture-type`. the checks of `invalid-parametrize` only apply to values written out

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

a shared base whose test classes each provide their own fixture:

```by
import pytest
from abc import abstractmethod

class Base:
    @pytest.fixture
    @abstractmethod
    def db(self) -> Database: ...

    def test_shared(self, db) -> None:
        ...  # `db` is a `Database` here

class TestMemory(Base):
    @pytest.fixture
    def db(self) -> Database:
        return Database()
```

## collection conventions

basedpython recognizes the tests pytest collects by the configuration's `python_files`, `python_classes` and `python_functions`, read from `pytest.toml`, `pytest.ini`, `pyproject.toml`, `tox.ini` or `setup.cfg` as pytest reads them. by default:

- test files: `test_*.py` or `*_test.py`
- test functions: `test_*` at module scope
- test classes: `Test*` classes without an `__init__` or `__new__` of their own, and their `test_*` methods

the methods of a `unittest.TestCase` are collected by their `test` prefix whatever the configuration says, as unittest's loader names them. where pytest may use more than one configuration for a module, a name counts only when every one of them collects it. an `-o` in `addopts` that changes one of these options applies from pytest 9.2 only, so that option isn't known and nothing is collected by it, while the others still apply. pytest 9.2 takes those overrides from a parse it makes before the plugins of the `pytest11` entry points load, which knows only pytest's own options, so an argument that starts with an option a plugin adds, such as xdist's `-nauto`, holds no `-o`

a function or class whose `__test__` is falsy isn't collected, and one whose `__test__` is `True` itself is collected whatever its name. a function's `__test__` is read where a module or class body assigns it, `check_thing.__test__ = True`, either where the test is bound or where the function is defined; one a decorator or another module sets isn't read

## running tests

`by run pytest` runs the tests where they are. a `.by` test module is collected as
the `.py` it transpiles to would be, its node id is its `.by` path, and pytest's cache
is the project's, so `--lf` works across runs:

```sh
by run pytest
by run pytest tests/test_calc.by::test_add
by run --coverage coverage.lcov pytest
```

under pytest-xdist, a run that names its tests by node id, as an editor runs the tests
it shows, starts no more workers than it names node ids, however `-n` asks for them, and
one that names a single node id runs as `-n 0` runs it, so a test debugged alone runs
where the debugger is. a node id counts once, whatever cases or `-k` selection it holds.
a run of one node id is a run without pytest-xdist: `worker_id` is `master`, there is no
`workerinput`, no `pytest_configure_node` runs, and a test that ends the interpreter ends
the run. a run of a file, a directory or the whole project starts the workers it asks
for, and so do `--dist each`, which runs every test in every worker, and workers `--tx`
names alone. what ran in the workers is in the `--coverage` report. see
[`by run`](../cli-reference.md#tests)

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
