# pytest

```toml
[environment]
python-version = "3.13"
python-platform = "linux"

[project]
dependencies = ["pytest==9.2.0"]

[analysis]
return-type-inference = "always"
```

## `pytest.fail`

Make sure that we recognize `pytest.fail` calls as terminal:

```py
import pytest

def some_runtime_condition() -> bool:
    return True

def test_something():
    if not some_runtime_condition():
        pytest.fail("Runtime condition failed")

        no_error_here_this_is_unreachable
```

## Builtin fixture types

A builtin fixture resolves through the real `_pytest` modules: `tmp_path` provides `pathlib.Path`,
so a parameter annotated otherwise is an error.

`test_builtins.py`:

```py
from pathlib import Path

def test_ok(tmp_path: Path) -> None:
    reveal_type(tmp_path)  # revealed: Path

def test_bad(tmp_path: int) -> None:  # error: [invalid-fixture-type]
    ...
```

## The `request` of a fixture and of a test

pytest passes a fixture a `SubRequest` and a test a `TopRequest`, each a private subclass of the
public `FixtureRequest`. A fixture may annotate its `request` as either class it is an instance of,
or as a union that holds one:

`test_request.py`:

```py
import pytest
from _pytest.fixtures import SubRequest, TopRequest

@pytest.fixture(params=[1, 2])
def number(request: SubRequest) -> int:  # ok
    return request.param

@pytest.fixture
def public(request: pytest.FixtureRequest) -> int:  # ok
    return 1

@pytest.fixture
def either(request: SubRequest | None) -> int:  # ok
    return 1

@pytest.fixture
# error: [invalid-fixture-type] "Fixture `request` provides `SubRequest`, but the parameter is annotated `TopRequest`"
def swapped(request: TopRequest) -> int:
    return 1
```

So may a test, a method included:

`test_top_request.py`:

```py
from _pytest.fixtures import SubRequest, TopRequest

def test_top(request: TopRequest) -> None: ...  # ok

class TestMethod:
    def test_method(self, request: TopRequest) -> None: ...  # ok

# error: [invalid-fixture-type] "Fixture `request` provides `TopRequest`, but the parameter is annotated `SubRequest`"
def test_swapped(request: SubRequest) -> None: ...
```

One that is not annotated is typed as the public class:

`test_unannotated_request.py`:

```py
import pytest

@pytest.fixture
def unannotated(request) -> int:
    reveal_type(request)  # revealed: FixtureRequest
    return 1

def test_unannotated(request, unannotated) -> None:
    reveal_type(request)  # revealed: FixtureRequest
```

`request.getfixturevalue("request")` gives the request it is called on:

`test_request_by_name.py`:

```py
import pytest
from _pytest.fixtures import SubRequest, TopRequest

@pytest.fixture
def by_name(request) -> int:
    again: SubRequest = request.getfixturevalue("request")  # ok
    wrong: TopRequest = request.getfixturevalue("request")  # error: [invalid-assignment]
    return 1

def test_by_name(request, by_name) -> None:
    again: TopRequest = request.getfixturevalue("request")  # ok
```

## A parameter annotated with a type variable

pytest calls a test or a fixture with the values of its fixtures, so a type variable in an
annotation is solved as in any other call:

`test_type_variable.py`:

```py
import pytest
from _pytest.fixtures import SubRequest

@pytest.fixture
def number() -> int:
    return 1

@pytest.fixture
def names() -> list[str]:
    return []

@pytest.fixture
def same[R: SubRequest](request: R) -> R:  # ok
    return request

def test_any[T](number: T, names: list[T]) -> None: ...  # ok
def test_bound[T: int](number: T) -> None: ...  # ok
def test_constrained[T: (int, str)](number: T) -> None: ...  # ok
```

A fixture that provides a union passes each call one value of it, which the type variable is solved
for:

`test_type_variable_union.py`:

```py
import pytest

@pytest.fixture(params=[1, "a"])
def value(request) -> int | str:
    return request.param

@pytest.fixture
def values() -> list[int] | list[str]:
    return [1]

def test_constrained[T: (int, str)](value: T) -> None: ...  # ok
def test_list[T](values: list[T]) -> None: ...  # ok
def test_one_member[T: int](value: T) -> None: ...  # error: [invalid-fixture-type]
```

A value outside the bound or the constraints of the type variable is reported, and so is one no type
variable makes fit:

`test_type_variable_mismatch.py`:

```py
import pytest

@pytest.fixture
def number() -> int:
    return 1

def test_bound[T: str](number: T) -> None: ...  # error: [invalid-fixture-type]
def test_constrained[T: (str, bytes)](number: T) -> None: ...  # error: [invalid-fixture-type]
def test_list[T](number: list[T]) -> None: ...  # error: [invalid-fixture-type]

class TestGeneric[T: str]:
    def test_method(self, number: T) -> None: ...  # error: [invalid-fixture-type]
```

## Fixture type mismatch across a conftest

A fixture defined in `conftest.py` resolves for a test in a sibling file; a parameter annotation the
fixture's type is not assignable to is an error.

`conftest.py`:

```py
import pytest

@pytest.fixture
def db() -> str:
    return "sqlite://"
```

`test_db.py`:

```py
def test_ok(db: str) -> None:
    reveal_type(db)  # revealed: str

def test_bad(db: int) -> None:  # error: [invalid-fixture-type]
    ...
```

## parametrize names and arity

Each value row's length is checked against the number of names.

A name is checked against the names the test uses, which take in those of every autouse fixture that
serves it. pytest's own plugin modules also bind type aliases, constants and imports, none of which
pytest takes for a fixture, since from pytest 8.4 only a fixture object is one.

`test_param.py`:

```py
import pytest

@pytest.mark.parametrize("a, b", [(1, 2), (3,)])  # error: [invalid-parametrize]
def test_add(a: int, b: int) -> None: ...
@pytest.mark.parametrize("a, missing", [(1, 2)])  # error: [invalid-parametrize]
def test_missing(a: int) -> None: ...
```

## Unannotated parameters take the fixture's type

An unannotated parameter is bound by pytest to the fixture of that name, so it takes the fixture's
provided type rather than staying gradual — for a user fixture, for a builtin like `tmp_path`, and
across a `conftest.py`.

`conftest.py`:

```py
import pytest

@pytest.fixture
def db() -> str:
    return "sqlite://"
```

`test_unannotated.py`:

```py
import pytest
from typing import Iterator

@pytest.fixture
def port() -> int:
    return 5432

@pytest.fixture
def handle() -> Iterator[bytes]:
    yield b""

def test_it(port, handle, db, tmp_path) -> None:
    reveal_type(port)  # revealed: int
    reveal_type(handle)  # revealed: bytes
    reveal_type(db)  # revealed: str
    reveal_type(tmp_path)  # revealed: Path
    # the injected type is usable: a real attribute resolves, a bogus one is an error
    reveal_type(tmp_path.name)  # revealed: str
    port.bit_length()
    port.no_such_method  # error: [missing-attribute]
```

## Parametrized names are arguments, not fixtures

A name `@pytest.mark.parametrize` supplies comes from the marker's value rows, not the registry, so
it is not fixture-typed even when a fixture of that name exists.

`test_parametrized.py`:

```py
import pytest

@pytest.fixture
def value() -> int:
    return 1

@pytest.mark.parametrize("value", ["a", "b"])
def test_it(value) -> None:
    # not `int`: the marker's name is an argument, so it takes the type of the marker's values
    # rather than the fixture's
    reveal_type(value)  # revealed: Literal["a", "b"]
```

The same holds of a name a `pytest_generate_tests` hook parametrizes directly:

`test_hook_parametrized.py`:

```py
import pytest

@pytest.fixture
def value() -> int:
    return 1

def pytest_generate_tests(metafunc: pytest.Metafunc) -> None:
    if "value" in metafunc.fixturenames:
        metafunc.parametrize("value", ["a"])

def test_it(value) -> None:
    reveal_type(value)  # revealed: value@test_it
```

## A `pytest_generate_tests` hook supplies the names it parametrizes

A name a hook parametrizes directly needs no fixture, and every other name still does.
`pytest.hookimpl` returns the hook itself.

`conftest.py`:

```py
import pytest

@pytest.hookimpl(tryfirst=True)
def pytest_generate_tests(metafunc: pytest.Metafunc) -> None:
    if "widget" in metafunc.fixturenames:
        metafunc.parametrize("widget", ["a"])
```

`test_generated.py`:

```py
def test_widget(widget) -> None:  # no diagnostic
    ...

# error: [unknown-fixture] "No fixture named `gadget` is defined"
def test_gadget(gadget) -> None: ...
```

Reading the test's item and the configuration off `metafunc`, even to pass them on, is taken to
supply no name, as the item and the configuration every other hook receives are:

`items/conftest.py`:

```py
import pytest

def selected(config: pytest.Config, definition: pytest.Item) -> bool:
    return definition.get_closest_marker("slow") is None and config.getoption("verbose") >= 0

def pytest_generate_tests(metafunc: pytest.Metafunc) -> None:
    if selected(metafunc.config, metafunc.definition):
        metafunc.parametrize("sprocket", ["a"])
```

`items/test_items.py`:

```py
def test_sprocket(sprocket) -> None:  # no diagnostic
    ...

# error: [unknown-fixture] "No fixture named `gadget` is defined"
def test_gadget(gadget) -> None: ...
```

Passing `metafunc` itself on may parametrize any name:

`opaque/conftest.py`:

```py
import pytest

def parametrize(metafunc: pytest.Metafunc) -> None:
    metafunc.parametrize("gadget", ["a"])

def pytest_generate_tests(metafunc: pytest.Metafunc) -> None:
    parametrize(metafunc)
```

`opaque/test_opaque.py`:

```py
def test_gadget(gadget) -> None:  # no diagnostic
    ...
```

## A fixture declared in a function may be bound under its name

A function may make a fixture it declares an attribute of its module, such as through `globals()`. A
name the decorator gives it is the only one it may be exposed under, and pytest names one given no
name by the attribute that holds it, which may be any.

`conftest.py`:

```py
import pytest

def make_runner(scope: str):
    @pytest.fixture(name=f"_{scope}_scoped_runner")
    def runner() -> int:
        return 1

    return runner

for scope in ("function", "session"):
    globals()[f"_{scope}_scoped_runner"] = make_runner(scope)
```

`test_declared.py`:

```py
def test_runner(_session_scoped_runner) -> None:  # no diagnostic
    ...

# error: [unknown-fixture] "No fixture named `_session_scoped_runer` is defined"
def test_misspelled(_session_scoped_runer) -> None: ...
```

`unnamed/conftest.py`:

```py
import pytest

def make():
    @pytest.fixture
    def inner() -> int:
        return 1

    return inner

globals()["thing"] = make()
```

`unnamed/test_unnamed.py`:

```py
def test_it(thing) -> None:  # no diagnostic
    ...
```

## The receiver of a fixture method is not a request

pytest reads a fixture method off an instance of its class, so the receiver is bound and not asked
for; a `staticmethod` has none. A function at module level is never bound.

`test_receivers.py`:

```py
import pytest

class TestFixtures:
    @pytest.fixture
    def bound(self, tmp_path) -> str:  # ok
        reveal_type(tmp_path)  # revealed: Path
        return ""

    @pytest.fixture
    @staticmethod
    def unbound(tmp_path, missing) -> str:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        return ""

@pytest.fixture
def module_level(self) -> str:  # error: [unknown-fixture] "No fixture named `self` is defined"
    return ""
```

## The mocks `mock.patch` passes are not requests

pytest leaves the parameters a patch fills with its mocks out of its requests, and resolves the
rest, under any decorator that gives back the function it is applied to. A decorator that is not
read may also apply a mark passing a parameter, so what pytest passes it under one is not verified.

`test_patched.py`:

```py
from unittest.mock import patch

@patch("os.getcwd")
def test_patched(getcwd, tmp_path, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    reveal_type(tmp_path)  # revealed: Path

def passthrough(function):
    return function

@passthrough
# error: [unverifiable-fixture-type] "where a decorator of `test_passthrough` that is not read may apply a mark passing `tmp_path`"
def test_passthrough(tmp_path, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    reveal_type(tmp_path)  # revealed: Path
```

## Test methods of a test class

pytest collects the `test*` methods of a `Test*` class, and resolves their requests through the
class before the module. A `parametrize` mark on the class supplies its names to every method.

`test_methods.py`:

```py
import pytest

@pytest.fixture
def number() -> int:
    return 1

class TestGroup:
    @pytest.fixture
    def text(self) -> str:
        return ""

    def test_method(self, number, text, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        reveal_type(number)  # revealed: int
        reveal_type(text)  # revealed: str

    def test_core(self, tmp_path) -> None:
        reveal_type(tmp_path)  # revealed: Path

    @staticmethod
    def test_static(tmp_path) -> None:
        reveal_type(tmp_path)  # revealed: Path

@pytest.mark.parametrize("value", [1])
class TestParametrized:
    def test_it(self, value, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        ...
```

## An asynchronous fixture without a plugin to run it

pytest fails a test that requests a coroutine function or an asynchronous generator function as a
fixture unless a plugin runs it, so with none installed the parameter stays gradual.

`test_async.py`:

```py
import pytest
from typing import AsyncIterator

@pytest.fixture
async def returned() -> int:
    return 1

@pytest.fixture
async def yielded() -> AsyncIterator[int]:
    yield 1

def test_it(returned, yielded) -> None:
    reveal_type(returned)  # revealed: returned@test_it
    reveal_type(yielded)  # revealed: yielded@test_it
```

## An indirectly parametrized name takes its fixture's type

`conftest.py`:

```py
import pytest

@pytest.fixture
def number(request: pytest.FixtureRequest) -> str:
    return str(request.param)
```

`test_indirect.py`:

```py
import pytest

@pytest.mark.parametrize("number", [1], indirect=True)
def test_all(number) -> None:
    reveal_type(number)  # revealed: str

@pytest.mark.parametrize("number, other", [(1, 2)], indirect=["number"])
def test_some(number, other) -> None:
    reveal_type(number)  # revealed: str
    reveal_type(other)  # revealed: Literal[2]

@pytest.fixture
def n(request: pytest.FixtureRequest) -> bytes:
    return b""

# pytest iterates a string `indirect` by its characters
@pytest.mark.parametrize("n, other", [(1, 2)], indirect="n")
def test_string(n, other) -> None:
    reveal_type(n)  # revealed: bytes
    reveal_type(other)  # revealed: Literal[2]

@pytest.mark.parametrize("missing", [1], indirect=True)
def test_missing(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

## A fixture a module imports

`helpers.py`:

```py
import pytest

@pytest.fixture
def imported() -> int:
    return 1

@pytest.fixture(name="named")
def _make_named() -> bytes:
    return b""
```

`test_imported.py`:

```py
from helpers import *
from helpers import _make_named

def test_it(imported, named) -> None:
    reveal_type(imported)  # revealed: int
    reveal_type(named)  # revealed: bytes
```

A name imported from where it is bound to something that is certainly not a fixture is reported, as
pytest fails it:

`values.py`:

```py
def plain() -> int:
    return 1

class Plain: ...
```

`test_not_fixtures.py`:

```py
import os
from values import plain, Plain

def test_function(plain) -> None:  # error: [unknown-fixture] "No fixture named `plain` is defined"
    ...
def test_class(Plain) -> None:  # error: [unknown-fixture] "No fixture named `Plain` is defined"
    ...
def test_module(os) -> None:  # error: [unknown-fixture] "No fixture named `os` is defined"
    ...
```

## A fixture's requests resolve against the test that asks for it

A `conftest.py` fixture may request a fixture only a test module below it declares, as pytest looks
a fixture's requests up from the test that asks for it. A name no module below it could give is
reported.

`tests/conftest.py`:

```py
import pytest

@pytest.fixture
def needs_local(local_only: int) -> int:  # ok
    return local_only

@pytest.fixture
def needs_nothing(defined_nowhere: int) -> int:  # error: [unknown-fixture] "No fixture named `defined_nowhere` is defined"
    return defined_nowhere
```

`tests/test_local.py`:

```py
import pytest

@pytest.fixture
def local_only() -> int:
    return 1

def test_it(needs_local) -> None:
    reveal_type(needs_local)  # revealed: int
```

## `pytest.importorskip`

`pytest.importorskip` either returns the requested module or skips the test. When ty can resolve the
module name, it checks attribute access just as it would for a regular import.

```py
import pytest

def test_factorial():
    math = pytest.importorskip("math")
    reveal_type(math)  # revealed: <module 'math'>
    assert math.factorial(5) == 120  # ok
    assert math.factoral(5) == 120  # error: [missing-attribute]
```

A dotted name selects the submodule. Optional arguments don't change which module pytest returns.

```py
def test_collections_abc():
    abc = pytest.importorskip(modname="collections.abc", reason="Requires collections.abc")
    reveal_type(abc)  # revealed: <module 'collections.abc'>
```

If the module cannot be resolved, we fall back to `Any`:

```py
def test_missing_dependency():
    reveal_type(pytest.importorskip("missing_dependency"))  # revealed: Any

def load(name: str):
    reveal_type(pytest.importorskip(name))  # revealed: Any
```

## `LocalPath.join` patch

Until all supported pytest versions include
[this fix](https://github.com/pytest-dev/pytest/pull/15618), we carry a patch that corrects the
annotation of the `join` method of the `LocalPath` instance returned by pytest's built-in `tmpdir`
fixture.

### Pytest's annotation

```py
from _pytest._py.path import LocalPath

def example(tmpdir: LocalPath):
    reveal_type(tmpdir.join)  # revealed: bound method LocalPath.join(*args: str | PathLike[str], abs: bool = False) -> LocalPath
```

### Custom stubs

A custom stub may already accept strings. We preserve its annotation, (including, for example, a
narrower choice of path types).

`/.venv/<path-to-site-packages>/_pytest-stubs/py.typed`:

```text
partial
```

`/.venv/<path-to-site-packages>/_pytest-stubs/_py/path.pyi`:

```pyi
from pathlib import Path

class LocalPath:
    def join(self, *args: str | Path, abs: bool = False) -> LocalPath: ...
```

```py
from _pytest._py.path import LocalPath

def example(tmpdir: LocalPath):
    reveal_type(tmpdir.join)  # revealed: bound method LocalPath.join(*args: str | Path, abs: bool = False) -> LocalPath
```

## Fixture parameters

We infer the types of eligible parameters for which pytest supplies fixture values at runtime.

`conftest.py`:

```py
import pytest

@pytest.fixture
def username() -> str:
    return "Ada"
```

`test_user.py`:

```py
import pytest

@pytest.fixture
def user_id(username) -> int:
    reveal_type(username)  # revealed: str
    return len(username)

def test_user(username, user_id, tmp_path):
    reveal_type(username)  # revealed: str
    reveal_type(user_id)  # revealed: int
    reveal_type(tmp_path)  # revealed: Path
    username.missing  # error: [missing-attribute]

def helper(username):
    reveal_type(username)  # revealed: username@helper

def test_annotated(username: object):
    reveal_type(username)  # revealed: object

# pytest passes no fixture to a parameter with a default
def test_default(username=None):
    reveal_type(username)  # revealed: username@test_default

# basedpython: a parametrized name takes the values it is given
@pytest.mark.parametrize("username", [1])
def test_parametrized(username):
    reveal_type(username)  # revealed: Literal[1]
```

## Inferring return types across fixtures

Inferred return types can be applied to fixture inference just as if the return types were manually
annotated. basedpython promotes an unannotated fixture's literal, as an undeclared attribute
assigned its value would be.

`test_user.py`:

```py
import pytest

@pytest.fixture
def username():
    return "Ada"

@pytest.fixture
def greeting(username):
    return username.upper()

def test_user(username, greeting):
    reveal_type(username)  # revealed: str
    reveal_type(greeting)  # revealed: str
```

## Cyclic fixture dependencies

We complete inference for cyclic fixture dependencies even when inference begins at the test
parameter. basedpython reports the cycle, which pytest refuses as it sets the test up, and leaves
the parameter untyped.

`test_cycle.py`:

```py
import pytest

def test_cycle(left):
    reveal_type(left)  # revealed: left@test_cycle

@pytest.fixture
def left(right):  # error: [cyclic-fixture-dependency]
    return right

@pytest.fixture
def right(left):  # error: [cyclic-fixture-dependency]
    return left
```

## Cycles in fixture discovery

Resolving `resource` in `test_use` creates an inference cycle via the request for `resource` in
`test_check`. We break the cycle by provisionally assuming that no fixture matches that request.
This lets us infer that `test_check` returns `None`, in which case pytest uses the default fixture
name, `resource`.

`test_use.py`:

```py
def test_use(resource):
    reveal_type(resource)  # revealed: int
```

`conftest.py`:

```py
from test_provider import resource
```

`test_provider.py`:

```py
import pytest

def test_check(resource):
    reveal_type(resource)  # revealed: int

@pytest.fixture(name=test_check(1))
def resource() -> int:
    return 1
```

## Generator and async fixtures

### Generator fixtures

We respect pytest's special handling of generators: we infer the yielded value of a generator but do
not alter an iterator that is returned directly.

basedpython leaves a decorated fixture untyped where calling what the decorators give may give a
generator: the type of a decorator's result doesn't say whether pytest finds a generator function
behind it, as a wrapper passed through a decorator typed `(F) -> F` is typed as the function it was
given.

`test_numbers.py`:

```py
from collections.abc import Callable, Generator, Iterable, Iterator
from contextlib import contextmanager
import pytest

@pytest.fixture
def number() -> Iterator[int]:
    yield 1

@pytest.fixture
def numbers() -> Iterator[int]:
    return iter([1])

@pytest.fixture
def label() -> Iterable[str]:
    yield "one"

@pytest.fixture
@contextmanager
def connection() -> Generator[str]:
    yield "connected"

def as_text(fn: Callable[[], int]):
    def wrapper() -> Iterator[str]:
        yield str(fn())

    return wrapper

@pytest.fixture(name="text")
@as_text
def text() -> int:
    return 42

def test_numbers(number, numbers, label, connection, text):
    reveal_type(number)  # revealed: int
    reveal_type(numbers)  # revealed: Iterator[int]
    reveal_type(label)  # revealed: str
    # basedpython: whether what `as_text` gives is a generator function isn't known from its
    # type, and pytest would iterate a generator function's result
    reveal_type(text)  # revealed: text@test_numbers
    with connection as value:
        reveal_type(value)  # revealed: str
```

### Async fixtures

A synchronous fixture provides an `Awaitable` directly. pytest itself doesn't run an `async def`
fixture, and basedpython types one only where a plugin known to run it is registered (see
[An asynchronous fixture without a plugin to run it](#an-asynchronous-fixture-without-a-plugin-to-run-it)),
so with none here the parameters of the async fixtures stay untyped.

`test_async.py`:

```py
from collections.abc import AsyncIterator, Awaitable
import pytest

async def get_value() -> int:
    return 42

@pytest.fixture
async def status() -> str:
    return "ready"

@pytest.fixture
async def resource() -> AsyncIterator[bytes]:
    yield b"data"

@pytest.fixture
def pending() -> Awaitable[int]:
    return get_value()

@pytest.fixture
async def nested() -> Awaitable[int]:
    return get_value()

class Client:
    def fetch(self) -> Awaitable[int]:
        return get_value()

# `use_fetch` replaces the async fixture with a synchronous method, so the plugin
# passes the awaitable directly to the test.
def use_fetch(_):
    return Client().fetch

@pytest.fixture(name="bound")
@use_fetch
async def bound() -> int:
    return 42

async def test_values(status, resource, pending, nested, bound):
    reveal_type(status)  # revealed: status@test_values
    reveal_type(resource)  # revealed: resource@test_values
    reveal_type(pending)  # revealed: Awaitable[int]
    reveal_type(nested)  # revealed: nested@test_values
    # basedpython: whether what `use_fetch` gives is a coroutine function isn't known from its
    # type, and a plugin would await a coroutine function's result
    reveal_type(bound)  # revealed: bound@test_values
```

### When a decorator makes the fixture value type ambiguous

When a decorator's return type makes it unclear whether the decorated fixture is a
generator/coroutine or a regular function returning the same type, the parameter stays untyped.

`test_decorated.py`:

```py
from asyncio import Future
from collections.abc import Awaitable, Callable, Iterator
import pytest

def identity[T](fn: Callable[[], T]) -> Callable[[], T]:
    return fn

@pytest.fixture
@identity
def items() -> Iterator[str]:
    yield "one"

@pytest.fixture
@identity
def pending() -> Awaitable[int] | None:
    return None

# A `Future` is awaitable, but neither a coroutine nor a generator is a
# `Future`, so pytest injects the `Future` itself.
@pytest.fixture
@identity
def scheduled() -> Future[int]:
    return Future()

def test_decorated(items, pending, scheduled):
    reveal_type(items)  # revealed: items@test_decorated
    reveal_type(pending)  # revealed: pending@test_decorated
    reveal_type(scheduled)  # revealed: Future[int]
```

## Generic fixtures

Nothing solves a fixture's own type parameters when pytest calls it, so they are left unknown. A
fixture method of a generic class is read with the type arguments the class a test is collected
under gives it.

`test_user.py`:

```py
import pytest

@pytest.fixture
def empty_list[T]() -> list[T]:
    return []

def test_empty_list(empty_list):
    reveal_type(empty_list)  # revealed: list[Unknown]

class Base[T]:
    default: T

    @pytest.fixture
    def username(self) -> T:
        return self.default

class TestUser(Base[str]):
    default = "Ada"

    def test_user(self, username):
        reveal_type(username)  # revealed: str
```

## Conditional fixture definitions

We union the return values of two equally viable fixture definitions.

`test_value.py`:

```py
import pytest
import random

if random.choice([True, False]):
    @pytest.fixture
    def value() -> int:
        return 1

else:
    @pytest.fixture
    def value() -> str:
        return "one"

def test_value(value):
    reveal_type(value)  # revealed: int | str
```
