# pytest support

basedpython understands pytest's fixture system. fixture parameters are typed from the fixtures they request, and tests using basedpython features work at runtime.

## what works

### fixtures and dependency injection

- fixture parameters resolve correctly by name
- go to definition, find references and hover follow the same resolution the checker types a parameter by, so a parameter goes to the fixture whose type it takes, and one pytest doesn't ask a fixture for, or that the checker leaves untyped, goes to none
- find references on a fixture lists where it is asked for, by every name it is registered under, a `name=` among them: each parameter naming it, and each string naming it in a `usefixtures` mark or a `request.getfixturevalue` call made on the `request` pytest gives a test or a fixture, in a lambda or a function nested in it too. a class's mark asks for the fixture each test the class collects is given, one it inherits included, and a name a `parametrize` mark passes directly asks for no fixture. what reads a parameter in the test's body reads the test's own local, and is listed from that parameter rather than from the fixture
- above each test it collects, an editor shows the autouse fixtures pytest sets up for it, `autouse: freeze_time, reset_cache`, those of the test's classes, its module, its conftests and its plugins, in the order pytest's `--setup-plan` lists them under `fixtures used`. clicking it goes to them. pytest autouses a name rather than a fixture, so a fixture of the same name nearer the test, autouse or not, is the one it sets up and the one shown, and a fixture that asks for its own name sets up the one it overrides too. a name the test asks the fixtures for is in its signature already, so it's left out, and so is one a `parametrize` mark passes it directly, which pytest sets up no fixture for, while a parameter with a default asks for nothing, so the name it spells is still autoused, and a test with no autouse fixtures, or whose autouse fixtures can't be known, has no lens. the setup functions pytest wraps in fixtures of its own, such as a module's `setup_module` or a `unittest.TestCase`'s `setUpClass`, aren't shown
- renaming a fixture renames every request that finds it: each parameter asking for it, with that parameter's uses in the body, and each string naming it in a `usefixtures` mark or a `request.getfixturevalue` call. the rename can start at the fixture's `def`, at any of those requests, or at the string of a `name=`, which is what a fixture with one is renamed by, leaving its function's name as it is. a rename that would change what any request is given is refused, saying why: a new name a test that sees the fixture already finds another fixture by, or that a test seeing it asks for, a fixture that overrides another of its name or is overridden by one, or that asks for its own name, a name a `parametrize` mark passes to the fixture with `indirect`, a request whose fixture can't be told, a request in the project that may ask for either name but whose name isn't written as one string, `request.getfixturevalue(name)`, or whose tests can't be told, such as a `getfixturevalue` call in a helper any test may call, a function asking for the fixture that already has the new name, as another parameter or a name its body binds or reads, and a fixture declared outside the project. renaming a parameter that asks for pytest's `request`, or for a fixture that can't be told, is refused too, since the new name would ask for something else
- an editor shows the fixture's type after an unannotated parameter pytest fills from it, `def test_write(tmp_path: Path)`, under the `fixtureParameterTypes` inlay hint setting
- completion offers the fixtures a test or a fixture may ask for while one of its parameters is named, each with the type the parameter takes from it and the fixture's docstring, and so do the strings pytest reads a fixture's name from: a `usefixtures` mark's, a `request.getfixturevalue` call's and the names of a `parametrize` mark that passes them to the fixtures with `indirect`, where only the fixtures the test uses are offered. the fixtures offered are those the lookup above finds, so of two of the same name the nearer one's type is shown, and only for a parameter pytest asks the fixtures for. a name the signature or the mark already gives isn't offered again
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
- tests collected more than once: pytest collects a test method again under every `Test*` class that inherits it, from a class it collects or one it doesn't, and a test function or class again in every test module that holds it, by importing it, through a class `type(...)` makes from it, or otherwise. a class a `type[...]` holds may be any subclass, whose attributes may give its tests any fixture, so what they're given there is untyped. a test's requests resolve under each class and module it's collected in, so a parameter takes what any of them gives it: a test method whose subclass overrides the fixture it asks for gets both types. a request no fixture answers under one of them is reported, naming the node pytest collects the failing test under as pytest does, by the module's path and the names it finds the classes by, such as `test_c.py::TestPick`, and a `parametrize` mark's name is checked against what any of them uses. a test is collected somewhere only maybe when the binding that holds it there is reached on some paths only or may hold something else, when the run may leave the module out, by a `collect_ignore` or `collect_ignore_glob` of a `conftest.py`, an `--ignore` or `--ignore-glob` in `addopts`, a `pytest_ignore_collect` hook, a `conftest.py` whose import may skip, or what of these can't be read, when a collection hook may mark, deselect or remove the tests it sees: a `pytest_collectstart`, `pytest_make_collect_report`, `pytest_collectreport` or `pytest_itemcollected` of a `conftest.py` that applies to it, or a `pytest_collection`, `pytest_collection_modifyitems` or `pytest_collection_finish` of any `conftest.py` the session loads, of a plugin other than pytest's own, or of a plugin one of these hooks registers with the plugin manager, as its body may by writing to an attribute or item, calling a method of a `list` other than one its module makes for itself, calling a function whose body may, or making a call that can't be read, a `pytest_make_collect_report` that may return a report of its own, or a `pytest_configure` that may write the options pytest selects tests by, such as `config.option.markexpr`, or an attribute pytest's `Config` has, such as `config.option` itself. an attribute a plugin gives the configuration, such as pytest-timeout's `config._env_timeout`, or an option a plugin adds, changes no test pytest selects. pytest-django's `pytest_collectstart` and `pytest_itemcollected` turn the tags `django.test.tag` gives a django test class or its methods into marks, which may be any, so of those two only pytest-django's leave just the tests of a class that may derive from `django.test.SimpleTestCase`, such as one whose bases aren't known, collected maybe. sorting or shuffling the tests keeps them all, as do anyio's `pytest_collection_finish`, which replaces an `anyio`-marked coroutine test with a copy for each backend, pytest-randomly's `pytest_collection_modifyitems` and the report pytest-html registers, a `pytest_collection` that only returns a value leaves collecting to the process that does it, as pytest-xdist's does, and a function whose name starts with `pytest_` counts as the hook its `hookimpl(specname=...)` names, when `addopts` may deselect it, by a `--deselect` its node id starts with, a `-m` expression its marks may not match, or any `-k` expression, when a `skip` mark, a `skipif` mark whose condition may hold, an `xfail` mark that may not run it, marks on every one of its parameter sets or a `pytest.skip`, `pytest.importorskip`, `pytest.fail`, `pytest.exit`, `raise` or import of a project module that may itself skip, or of a package it's in, that its module's import may run, may skip it, as may the import of a package the test module is in, or when the run may not look in the module, as `testpaths` or the paths `addopts` gives may leave it out, or when it's an async generator function pytest-asyncio may give an `asyncio` mark, as its auto mode does every one, since pytest-asyncio has pytest not run such a test. what it's given there types its parameters, but a request it isn't answered there is never reported. a condition is read as it is at runtime, where `TYPE_CHECKING` is false and the python version and platform may be any the configuration allows, and otherwise by its type, so one that's always false, such as a comparison of `sys.version_info` that never holds, has its mark do nothing; a string condition, which pytest evaluates, is read only where it's a constant, and a `condition=` given alongside positional conditions is read alone, as pytest does. a module's `pytest.skip` is read through what its names resolve to, so a method of that name isn't one, and a call in a branch that never runs at runtime isn't either. a fixture that may call `pytest.skip`, and a hook that runs as a test is set up, such as `pytest_runtest_setup`, that may, don't stop a request no fixture answers from being reported, as code after any call that may raise is still checked
- `request`: a test or fixture that asks for `request` may look any fixture up through `request.getfixturevalue`, so every fixture its tests see may be used for them
- fixture shadowing: fixtures in the current module take precedence over conftest, and both over plugins. a name a module or conftest assigns, or imports from something that isn't a fixture, is not looked up in plugins. a name parametrized directly, by a mark, a `pytestmark` or a `pytest_generate_tests` hook of the module, a class, a conftest or a plugin, shadows every fixture of its name, as pytest gives it a fixture of its own
- conftests: a `conftest.by` holds fixtures as a `conftest.py` does. pytest loads no conftest above the directory of its configuration file, so neither is looked up. without a configuration file, pytest 8.1 and later take the nearest `pyproject.toml` for one and earlier versions don't, so a fixture of a conftest above it is neither typed nor reported
- a fixture's own requests: pytest looks them up from the test that uses the fixture, so a fixture's parameter takes what the tests that may use it are given: a `conftest.py` fixture may request a fixture only a test module below it declares, and one a test module or class overrides for its own tests gives the parameter both types. a test that doesn't use the fixture doesn't count, and a name a test that may use it parametrizes directly, by a mark or a `pytest_generate_tests` hook, leaves the parameter untyped. a request no such test is given is reported only when no module whose tests may ask for the fixture could give them the name: a module below the `conftest.py`'s directory, a test module itself for its own fixtures, a class that inherits a class's fixture, or a module that holds the fixture by importing it. a plugin's fixture serves every session that registers the plugin. one of the project's own is typed by what the project's tests give it, and a request they don't answer, or one asking for the fixture it overrides, is neither typed nor reported. an installed plugin's body isn't checked, so its requests resolve from where it's declared
- fixture name overrides: `@pytest.fixture(name="custom_name")`
- what may be a fixture: from pytest 8.4 an attribute is a fixture only when its value is exactly the object `pytest.fixture` makes, so a binding whose type rules that out, such as a class, a type alias, a number or what a function annotated to return something else returns, holds none. a request for its name is reported, and it doesn't stop a misspelt `parametrize` name from being reported. earlier versions take any object that carries a fixture marker attribute, which can be given to most objects at runtime, so there a binding the checker doesn't read as a fixture's declaration or a plain function, class, constant or module may hold one. the version is the `version_tuple` pytest's `_pytest._version` records; a pre-release of 8.4.0, or a version that can't be read, counts as an earlier one

### test parametrization

- `@pytest.mark.parametrize` checks arity and can validate literal parameter values
- a name a `parametrize` mark passes must be one the test uses, as pytest checks it: one it asks the fixtures for, one its `usefixtures` marks, the configuration's `usefixtures` option or an autouse fixture serving it gives, one a `pytest_generate_tests` hook adds to `metafunc.fixturenames`, or one that the fixtures of any of these ask for in turn. a name it doesn't use is reported only when every name it may use is read. a binding that may hold an autouse fixture the checker doesn't read, a `pytest_pycollect_makeitem` hook of a plugin or `conftest.py` other than pytest's, anyio's and pytest-asyncio's, which only replaces the items the others make, a hook that adds a name it doesn't spell, or a decorator other than a mark, `staticmethod`, `classmethod` or `mock.patch` leaves it unreported. which bindings may hold a fixture depends on pytest's version, see below
- whatever else pytest refuses of a `parametrize` mark as it collects the test is reported too, as `invalid-parametrize`, for the test's own marks and those of its classes and its module: a value set of other than as many values as there are names, or one that's no sequence, a name given twice, by one mark or by two, `request`, an `ids` list of other than as many ids as there are value sets, `pytest.HIDDEN_PARAM` hiding more than one set's id, an `indirect` list naming a name the mark doesn't pass, a `pytest.param` given a `usefixtures` mark, from pytest 8.4, and what the configuration refuses: two sets given one id under `strict_parametrization_ids`, a string value too long for an id under `parametrize_long_str_id_strategy = disallow`, and no value sets under `empty_parameter_set_mark = fail_at_collect`. each is read off values written out where the mark is applied, so a value code builds, or a mark a variable holds, leaves it unreported, and a `pytest_make_parametrize_id` hook leaves what the configuration refuses of ids unreported. nothing is reported where something may change the marks before pytest applies them: a `pytest_generate_tests` hook that may change the marks of `metafunc.definition`, which one that only reads a mark other than `parametrize` off it by name does not, or code of the module or class body that binds the test or its classes and gives them a mark beyond their decorators, or uses them in a way that may change their marks, nor for a test pytest may not collect, or may collect in its own way: one only some paths bind, one of a module whose import may skip, one a falsy `__test__` may leave out, a generator test, or one of a module a collection hook, a `pytest_pycollect_makemodule` or `pytest_pycollect_makeitem` hook or `-p no:python` may collect otherwise. a mark's error is reported once, at the mark, whichever tests it fails. a mark applied to a fixture, above or below `@pytest.fixture`, is reported as `marked-fixture` from pytest 9, which refuses it as the module is imported, while pytest 8 only warns, where importing the module certainly defines the fixture. pytest then collects none of the module's tests, or none of the class's, and an editor reading the tests from the text lists the error in their place
- a name parametrized with `indirect=True`, or listed in `indirect=[...]`, goes to the fixture of that name as `request.param`, so the test receives that fixture's value and the parameter takes its type. pytest iterates a string `indirect` too, so `indirect="ab"` passes `a` and `b`. a name with no such fixture is reported. an `indirect` that isn't a literal `bool`, string, or list or tuple of names leaves the parameter untyped
- an editor names each value of a `parametrize` mark's parameter sets with the name the mark passes it by, `[(input_num=1, expected=2), pytest.param(input_num=3, expected=6, id="three")]`, under the `parametrizeArgumentNames` inlay hint setting, in place of the `argnames=` and `argvalues=` the mark's call would otherwise show. the values of a tuple or list display and the positional values of a `pytest.param` are named, wherever the mark is written: a test's or a class's decorator, a `pytestmark` or a variable. an unpacked value takes as many names as its type says it holds values, and the values after one whose length isn't known, or past the last name, aren't named. a mark of one name written as a string passes each set whole, so its values aren't named, and neither are those of a string of one name ending in a comma, which pytest 9.1 and later unpack and earlier versions pass whole
- basedpython enum variants work as parametrize values

### transpilation compatibility

- fixture functions written in `.by` work correctly: decorators survive, parameter names survive, type injection works at runtime
- `yield` fixtures transpose correctly
- `?:` and other basedpython features work inside test bodies and fixtures
- under `by run pytest`, every line of a `.by` test module or `conftest` runs as that line of the `.by` — its top level, class bodies, comprehensions and lambdas as much as its tests — with pytest's assertion rewriting intact, so a failure is reported, and a debugger stops at a breakpoint, at the line as written

## limitations and workarounds

### plugins that cannot be read

a plugin whose module doesn't resolve, whether one of pytest's core plugins, an entry point, a `-p` in `addopts` or a `pytest_plugins` names it, provides no fixture, as pytest fails to load it. one installed only as a compiled module, which the checker can't read without a stub, is the same. any fixture may come from a plugin that can't be read: one whose entry point names an object other than a module or one of its classes, one named by a `pytest_plugins` that is computed or changed, one that makes a fixture by other means than pytest's decorator, or one whose `pytest_generate_tests` hook hands `metafunc` itself to other code. a parameter no other fixture satisfies is then neither reported as unknown nor typed. the same goes for a plugin blocked in native toml configuration, which only pytest 9 and later reads

### decorators that may change the signature

pytest reads the parameters of the function a decorator gives back. a decorator whose type says it gives back the function it's applied to, such as `def passthrough(f): return f` or one typed `(F) -> F`, leaves them as they are, and so do marks and `mock.patch`. under any other decorator, such as hypothesis' `given` or one built on `functools.wraps`, no parameter of the test is resolved, reported or typed. neither is one under a decorator applied above a patch, which gives back a function of its own

a `pytest_generate_tests` hook that only calls `metafunc.parametrize` with names it spells, and reads nothing else of `metafunc` than `fixturenames`, `definition` and `config`, leaves just those names unreported, and a name it parametrizes with `indirect=True` still needs a fixture. what a hook writes through `metafunc.definition` or `metafunc.config`, which through private api can add fixtures, is ignored by design. a fixture whose name is an f-string, such as `name=f"_{scope}_runner"`, leaves unreported only the names its literal text matches

a binding that may hold a fixture of any name, such as a fixture whose decorator's `name` isn't literal text, what a call returns, or a value typed `Any`, leaves every name its module or class doesn't otherwise provide unreported and untyped, in a test module or `conftest.py` as in a plugin. editor completion offers only the fixtures that are found, never a name such a binding may hold. an import that doesn't resolve binds no fixture: pytest fails to import the module that makes it, so a name it binds, by name or with a star import, from a module that doesn't resolve, or from one that provides nothing of that name, by a binding, a submodule, a module `__getattr__` or a write to its own namespace, holds none, nor a hook. a statement that reads such a name before anything else, such as `random = Factory.instance`, `made = make_fixture()` or a decorator made of it, fails before it binds anything, so it holds none either, while a fallback bound where the import fails is read as any other binding. a dependency missing from the environment the checker reads, or installed only as a compiled module without a stub, then has its fixtures reported as unknown; where that's wrong, disable `unknown-fixture`. the fixtures that are found keep their types. whether a binding may hold a fixture is read off its type, a test's own as much as any other, so a test function under a decorator that may make a fixture of it, at a module's top level as in a class, leaves the unanswered requests of its scope unreported

a fixture declared inside a function of a plugin, a test module or a `conftest.py` may be bound to it later, as pytest-asyncio binds its `_{scope}_scoped_runner` fixtures through `globals()`. it leaves unreported the name its decorator gives it, the names its f-string name matches, or, when it's given no name or one that isn't literal text, any name, since pytest then names it by the attribute that holds it. what a module writes to its own namespace, through `globals()`, `vars()`, `setattr(sys.modules[__name__], ...)` or an attribute of one of its classes, leaves unreported the name it writes, or any name when that isn't literal text; a fixture the module's own scope writes under a literal name outside any compound statement, `globals()["written"] = declared`, where nothing else binds, writes or deletes that name, is found under that name with its type, and so do `exec`, and a module `__getattr__` with a `__dir__`. these are the builtins: a `globals`, `vars`, `setattr`, `exec` or `eval` the module binds itself writes nothing to its namespace. a write to a module from another module isn't read

a class whose base defines `__init_subclass__`, whose metaclass is neither `type` nor one of the standard library's, or whose body writes to `locals()` may be given fixtures of any name when it's made, so a request its hierarchy doesn't answer is left unreported. pytest reads a class's attributes from the class, so a descriptor's `__get__`, a `staticmethod` among them, decides what one holds

what the checker never reaches may still run: it reads `TYPE_CHECKING` as true, and the python version as the configured one, the earliest the tests may run on. a fixture declared only where `TYPE_CHECKING` is false, or on a branch for a later python version, leaves its name unreported. a branch for an earlier version never runs

the tests pytest collects are looked for in the test modules of the project's first-party roots, leaving out virtual environments, which pytest doesn't collect from unless run with `--collect-in-virtualenv`, the directories the configuration's `norecursedirs` names, by default `build`, `dist`, `node_modules` and hidden ones, among others, and what the configuration's `testpaths`, read from the configuration file's directory, doesn't reach: a directory or file it names, or what a `glob` pattern of it matches. paths `addopts` gives take its place, a node id naming only the tests whose ids start with it, and an argument that follows an option a plugin declares in its `pytest_addoption` is that option's value or a path as the declaration's `action` and `nargs` say, so `--cov src` gives no path. an argument that may be the value of an option the checker can't read a declaration of, and names no path, is that option's, as pytest would refuse it as a path. an `-o` that overrides `testpaths` or `norecursedirs` applies from pytest 9.2 only, so a module only one of the values reaches is collected only maybe. only those test modules and the `conftest.py` files that apply to them may give a fixture's requests their names, or hold a fixture without declaring it: a module pytest doesn't collect holds no test that could ask. a value the checker can't see into, such as a `Test*` class's base that doesn't resolve or a `test*` attribute typed `Any`, holds only what it can't see, as `Any` does everywhere else: it's never taken to hold one of the project's tests, so it changes nothing for them. the tests of a class with such a base stay untyped

fixtures a plugin creates as it runs, as pytest-factoryboy's `register` does, can't be seen, and neither can a plugin registered with `pluginmanager.register`, so a parameter asking for one may be reported

a test whose value the checker can't identify as a function, such as what a `functools.wraps` wrapper typed with a `ParamSpec` gives back, isn't collected. a `parametrize` mark a decorator applies inside its own body, or a loop applies, isn't read for the names it passes, so under a decorator typed `(F) -> F` a name such a mark parametrizes is typed by the fixture of its name. a decorator that isn't a mark is followed to its source, the project's or an installed package's: one whose body may give a mark that may skip to what it's handed or what it returns, through any name that may hold either, such as a `wrapper.pytestmark` it writes, a mark decorating the `def wrapper` it returns or a function it hands its argument to, or returns what may be a mark, or one with no source to read, such as one a stub alone declares, has the test collected only maybe, and so does a use of what it's handed that isn't read and may write its attributes, such as `vars(f)[...] = ...`. a `functools.wraps` wrapper that marks nothing, a decorator of the standard library's such as `mock.patch`, or one that hands back what it's given leaves it certain, and `functools.partial(f, ...)` is read as `f`. a module or class body gives a test or class marks after binding it the same way, through any name that may hold it: `test_it = pytest.mark.skip(test_it)`, a `pytestmark` written to it, to an alias of it or in a loop over it, or a statement's own call it's handed to, which isn't read and may give any mark. the marks `-m` matches are all of these. a mark is `pytest.mark.<name>`, read by the type of `pytest.mark`, with the arguments every call made of it gives, `with_args` included. one a name or a module's attribute holds, such as `slow = pytest.mark.slow` or `marks.slow`, is read through the definitions of it that may run at runtime and reach the decorator, as any other value is, through imports, unpackings of tuple displays and, in a class body that may not have bound the name yet, the module's bindings as they are when the class statement runs; `skipif = pytest.mark.skipif` then `@skipif(cond)` gives the same mark as `@pytest.mark.skipif(cond)`. one held in a way that isn't read, one whose type may be a mark, or one held by definitions that pass different names, may parametrize any name and may skip. a `pytestmark` list that may be changed after it's made, through `append`, an item written or any other use of a name that holds it, through an attribute or item it's handed to, or through the namespace `globals()`, `vars()` or `locals()` gives, isn't read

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
