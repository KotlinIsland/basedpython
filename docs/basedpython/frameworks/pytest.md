# pytest support

the type checker gives a test's parameters the types of the fixtures and parametrized values
that pytest passes them:

```by
import pytest

@pytest.fixture
def user_id() -> int:
    return 1

@pytest.mark.parametrize("name", ["ada", "grace"])
def test_user(user_id, name):
    user_id  # int
    name     # "ada" | "grace"
```

it reports a request for a fixture that does not exist, and a value that does not match an
annotated parameter. there is nothing to set up: pytest ships its own type annotations

## fixtures and dependency injection

### which fixture a parameter gets

a parameter without a default gets the fixture of its name, looked up as pytest does: in the test's
class and its bases, then the module, then the `conftest.py` files above it, then the plugins

- a fixture sees the fixtures of its own scope and those further out. a fixture outside a class does
    not see the class's fixtures
- a fixture that a test module or a `conftest.py` imports counts as its own, under the imported name
- `@pytest.fixture(name="...")` sets the name
- `conftest.by` works like `conftest.py`. as in pytest, no `conftest` above the directory of the
    configuration file is loaded, and `--noconftest` and `--confcutdir` in `addopts` are followed
- `@pytest_asyncio.fixture` declares a fixture too
- fixtures of pytest and of installed plugins have the return types they declare. a plugin fixture
    without a return type is untyped
- a plugin named in `pytest_plugins` counts, and one that `addopts` disables does not. from pytest 9.2
    the name can be that of an entry point, such as `xdist`
- parameters that `mock.patch` fills are not fixtures
- a name that a `parametrize` mark passes directly is not looked up as a fixture

`request.getfixturevalue("db")` has the type of the fixture `db`

### the type a fixture provides

| fixture                                     | type                                                    |
| ------------------------------------------- | ------------------------------------------------------- |
| with a return type                          | the return type                                         |
| without a return type                       | the returned value's type, with `"eu"` widened to `str` |
| one that yields                             | what it yields, so `T` for `Iterator[T]`                |
| an abstract fixture                         | the return type                                         |
| one that returns `Never`                    | untyped                                                 |
| one that returns its own type variable      | untyped                                                 |
| one in a generic class                      | the type for the type arguments of the test's class     |
| `async def`, run by pytest-asyncio or anyio | the awaited value                                       |
| `async def`, with no such plugin            | untyped                                                 |

pytest-asyncio runs all async fixtures in auto mode, and only those with `@pytest_asyncio.fixture`
in strict mode. anyio runs them for tests that use its `anyio_backend` fixture

decorators below `@pytest.fixture` are applied first. the fixture is untyped when the decorated
result could be a generator or a coroutine

`@override`, `@final` and `@abstractmethod` can be above or below `@pytest.fixture`

a shared base class can declare an abstract fixture that each test class provides:

```by
import pytest

class Database

class Base:
    @pytest.fixture
    abstract def db(self) -> Database

    def test_shared(self, db) -> None:
        ...  # `db` is a `Database` here

class TestMemory(Base):
    @pytest.fixture
    override def db(self) -> Database:
        return Database()
```

### tests that run in several places

pytest runs an inherited or imported test again in each class or module that has it, and the
fixtures can differ there. a parameter's type comes from the place the test is written in. what the
other places pass is checked against that type:

```by
# test_inherited.by
import pytest

class TestBase:
    @pytest.fixture
    def impl(self) -> int:
        return 1

    def test_impl(self, impl) -> None:
        ...  # `impl` is an `int` here, from `TestBase`

class TestStr(TestBase):
    @pytest.fixture
    override def impl(self) -> str:
        return ""
```

```text
error[inconsistent-fixture-type]: `test_impl` is collected under `test_inherited.by::TestStr`, where `impl` provides `str`, but its body was typed with `int`
error[incompatible-method-override]: Invalid override of fixture `impl`: Provides `str`, where `TestBase.impl` provides `int`
```

to accept both, annotate the parameter with a type that covers every place: `impl: int | str`

in the other places, a missing fixture is only reported when pytest is sure to run the test there. it is
not reported when the test may be skipped or deselected, or when a hook may remove it

### untyped parameters, and how to type them

a parameter is untyped when the place it is written in does not say what pytest passes. nothing is
reported for it. annotate it with the type that every test passes, and each test is checked against
the annotation. this happens for:

- a `conftest.py` fixture that requests a fixture which only the directories below declare
- a test method of a class pytest does not collect, such as a mixin, unless the class or a base
    declares a fixture
- a test in a module pytest does not collect, such as shared tests that test modules import
- a fixture in a helper module that requests anything but a plugin's fixture
- a fixture whose type is untyped in the table above
- `request.param` in a fixture without `params`

turn on `untyped-fixture-request` to find test parameters like this. it is off by default, and names
the type to write when it is known:

```text
warning[untyped-fixture-request]: `test_roundtrip` is not known to be a test where it is written, so `backend` is not typed with what pytest passes it
info: annotate `backend` with `str`, what pytest passes it, to check the body against it
```

```toml
[tool.basedpython.rules]
untyped-fixture-request = "warn"
```

### in an editor

- go to definition, hover and find references work on fixture parameters, and on fixture names in
    strings: in `usefixtures`, in `request.getfixturevalue` and in a `parametrize` mark with `indirect`
- completion offers fixture names in the same places, with their types. in a `parametrize` mark it
    offers the test's parameters
- rename changes a fixture and every request for it. for a fixture with a `name=`, it changes the
    name and not the function. it is refused, with the reason, when it could change what a test gets:
    for example when the new name is already a fixture, or when the fixture overrides another one
- inlay hints show the type of an unannotated parameter (`ty.inlayHints.fixtureParameterTypes`), and
    name the values in a `parametrize` mark (`ty.inlayHints.parametrizeArgumentNames`)
- a code lens above each test lists the autouse fixtures that run for it, as in
    `autouse: freeze_time, reset_cache · 1 from pytest-django`. your project's fixtures are named, and those
    of installed plugins are counted per plugin. fixtures the test requests itself and plugin fixtures that
    start with `_` are left out

## test parametrization

a `parametrize` mark gives a parameter the union of the types of its values:

```by
@pytest.mark.parametrize("x, y", [(1, "a"), pytest.param(2.5, None)])
def test_pair(x, y):
    x  # 1 | 2.5
    y  # "a" | None
```

- marks on the test, on its classes and in `pytestmark` all count
- the values can be an iterable, such as an enum class: `parametrize("color", Color)` gives `color` the type
    `Color`
- an annotated parameter is checked against each value. a wrong one is reported at the value, as
    `invalid-fixture-type`: `` `parametrize` passes `"a"` to `x`, which is annotated `int` ``
- with `indirect`, the value goes to the fixture as `request.param`, and the parameter gets what the fixture
    provides
- in a fixture with `params`, `request.param` has the type of the values

the parameter is untyped when the values cannot be read:

- the mark is stored in a variable
- a value contains a lambda
- `indirect` is not a literal
- a `pytest_generate_tests` hook can change the test's marks

an annotated parameter is then reported as `unverifiable-fixture-type`

`invalid-parametrize` reports a mark that pytest refuses:

- a name the test does not use
- a value set with more or fewer values than there are names
- a name given twice, or the name `request`
- an `ids` list with more or fewer ids than there are value sets
- `pytest.HIDDEN_PARAM` as the id of more than one value set
- an `indirect` list with a name the mark does not pass
- a `usefixtures` mark in a `pytest.param`, from pytest 8.4
- what the configuration forbids with `strict_parametrization_ids`, `parametrize_long_str_id_strategy` and
    `empty_parameter_set_mark`

## marks

`unknown-mark` reports a mark that pytest refuses: an unregistered one when strict markers are on, a
misspelling of `parametrize`, or a name that starts with `_`. nothing is reported when a plugin or hook
could register marks in a way that cannot be read

completion after `pytest.mark.` offers the registered marks: pytest's own, those of the configuration's
`markers` option, and those that plugins and `conftest.py` files add with `addinivalue_line`. hovering a mark
shows its description, and go to definition opens the line that registers it

## the diagnostics

| rule                           | default | what it reports                                                                                        |
| ------------------------------ | ------- | ------------------------------------------------------------------------------------------------------ |
| `unknown-fixture`              | error   | a parameter, `usefixtures` or `getfixturevalue` name with no fixture                                   |
| `invalid-fixture-type`         | error   | a fixture or a parametrized value that does not match the parameter's annotation                       |
| `inconsistent-fixture-type`    | error   | a test that also runs in another class or module, and gets a value of another type there               |
| `unverifiable-fixture-type`    | warn    | an annotated parameter whose value may come from something that cannot be read                         |
| `untyped-fixture-request`      | ignore  | an unannotated parameter of a test that is only collected elsewhere                                    |
| `incompatible-method-override` | error   | a fixture that overrides a base class's fixture and provides another type                              |
| `abstract-method-call`         | error   | a test that runs with an abstract fixture nothing overrides                                            |
| `fixture-scope-mismatch`       | error   | a fixture that requests one of a narrower scope, such as a `session` fixture that requests `tmp_path`  |
| `cyclic-fixture-dependency`    | error   | fixtures that request each other                                                                       |
| `missing-request-param`        | error   | `request.param` in a test, or in a fixture that is never parametrized                                  |
| `direct-fixture-call`          | error   | a fixture that is called as a function                                                                 |
| `invalid-parametrize`          | error   | a `parametrize` mark pytest refuses (see [test parametrization](#test-parametrization))                |
| `marked-fixture`               | error   | a mark on a fixture, with pytest 9 or later                                                            |
| `unknown-mark`                 | error   | a mark pytest refuses by its name                                                                      |
| `unreadable-naming-pattern`    | warn    | a hook that changes the [collection conventions](#collection-conventions) in a way that cannot be read |

errors that would fail a test when it runs, such as `direct-fixture-call`, are not reported for tests that may be
skipped or are marked `xfail`

## collection conventions

tests are found with the `python_files`, `python_classes` and `python_functions` options of the pytest
configuration. by default:

- test files: `test_*.py` or `*_test.py`
- test functions: `test*` at module scope
- test classes: `Test*` classes without an `__init__` or `__new__`, and their `test*` methods

`.by` files count under the name of the `.py` file they transpile to

- `testpaths`, `norecursedirs`, `collect_ignore`, `addopts` and `__test__` are followed. an `-o` override of a
    collection option in `addopts` is only applied from pytest 9.2, so with one the option counts as unknown
- a class with `ABCMeta` that still has an abstract member is not collected. an `abstract class` in a `.by` file has
    no `ABCMeta`, so pytest does collect it
- methods of a `unittest.TestCase` are collected by their `test` prefix
- a `pytest_configure` hook can add a pattern with `config.addinivalue_line("python_functions", "check_")`. it has to
    run every time and use a literal pattern. other writes are reported as `unreadable-naming-pattern`

## running tests

```sh
by run pytest
by run pytest tests/test_calc.by::test_add
by run --coverage coverage.lcov pytest
```

`.by` tests are named by their `.by` path, assertions are rewritten, and failures are reported at the `.by` line. see
[`by run`](../by-run.md#tests) for pytest-xdist and other details

tests can also run from a build, where they are named by their `.py` paths:

```sh
by build
python build/_by_launch.py -m pytest build/tests
```

## limitations

### plugins that cannot be read

a plugin that is a compiled module without stubs, or that does not resolve, provides no fixtures. fixtures that a
plugin creates while it runs, as pytest-factoryboy's `register` does, are not seen either, so requests for them can be
reported. turn `unknown-fixture` off if that is wrong for your project

when a plugin or binding could provide a fixture of any name, a request that nothing else answers is not reported and is
untyped

### decorators

under a decorator that may change a test's signature, such as hypothesis's `given`, no parameter is resolved or checked.
a decorator typed as returning the same function, a mark and `mock.patch` are followed

### options of a single run

`-p` and `--asyncio-mode` on the command line, and the `PYTEST_PLUGINS`, `PYTEST_ADDOPTS` and
`PYTEST_DISABLE_PLUGIN_AUTOLOAD` environment variables, are not taken into account. only the configuration files are read

### fixtures for other python versions

`TYPE_CHECKING` counts as true, and the python version is the configured one. a request for a fixture that is only
declared on a branch for a later version is not reported

### values that cannot be read

`unverifiable-fixture-type` names the source that could not be read, such as:

- a `parametrize` mark or `params` that are not written out where they are applied
- a decorator that is not a mark
- a `pytest_generate_tests` or `pytest_pyfunc_call` hook
- a fixture that is registered in a loop or through `globals()`
- a module that passes itself to other code, as `register(sys.modules[__name__])` does, which may set any fixture on it
- a fixture that two installed plugins provide

annotate the parameter with the type every source passes, or with `Any`

## see also

- [pytest documentation](https://docs.pytest.org/)
- [using basedpython features with frameworks](index.md#basedpython-features-and-framework-compatibility)
