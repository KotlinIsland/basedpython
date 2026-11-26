# pytest (mock stubs)

Hermetic pins for the *mechanism* of ty's dedicated pytest support, using minimal hand-written stubs
that mirror the shapes pytest ships inline: the `@pytest.fixture` decorator (defined in
`_pytest.fixtures`). The `external/pytest.md` suite checks the same behaviours — plus builtin
fixtures and `parametrize` — against the real package.

pytest fills a test or fixture parameter by *name* from a registry: the function's own module, then
the `conftest.py` chain, then the plugins the session registers — pytest's own, and those of
installed distributions. A parameter annotation that disagrees with the resolved fixture's type is
an error; the fixture's provided type is its return annotation, with a yield fixture's `Iterator[T]`
/ `Generator[T, ...]` unwrapped to `T`. An *unannotated* parameter takes that provided type instead
of the implicit `Unknown` an ordinary parameter would get.

## Fixture resolution and type checking

A fixture defined in the same module resolves for a same-module test. The provided type is the
fixture's return type (yield fixtures unwrap to the yielded element); `@pytest.fixture(name=...)`
renames it. An annotation that the provided type is not assignable to is an error.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_resolution.py`:

```py
import pytest
from typing import Iterator

@pytest.fixture
def number() -> int:
    return 1

@pytest.fixture(name="renamed")
def _make_text() -> str:
    return "x"

@pytest.fixture
def payload() -> Iterator[bytes]:
    yield b""

def test_ok(number: int, renamed: str, payload: bytes) -> None:
    reveal_type(number)  # revealed: int
    reveal_type(renamed)  # revealed: str
    reveal_type(payload)  # revealed: bytes

def test_bad(number: str) -> None:  # error: [invalid-fixture-type]
    ...
```

## conftest chain and shadowing

A fixture from a `conftest.py` above the test file resolves for it. A fixture the module defines
itself shadows a `conftest.py` fixture of the same name, and a nearer `conftest.py` shadows a
farther one — pytest's resolution order.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def shared() -> int:
    return 1

@pytest.fixture
def overridden() -> int:
    return 1
```

`pkg/conftest.py`:

```py
import pytest

@pytest.fixture
def overridden() -> str:
    return "nearer"
```

`pkg/test_chain.py`:

```py
import pytest

@pytest.fixture
def local() -> bytes:
    return b""

def test_it(shared: int, overridden: str, local: bytes) -> None:
    # `shared` from the root conftest, `overridden` from the nearer `pkg/conftest.py`
    reveal_type(shared)  # revealed: int
    reveal_type(overridden)  # revealed: str
    reveal_type(local)  # revealed: bytes
```

## A fixture a module imports

pytest takes every attribute of a test module or `conftest.py` that holds a fixture, so a fixture it
imports is one it provides, under the name it is imported as unless its decorator names it. A star
import leaves out the names that start with an underscore. A name an import binds that may hold a
fixture the model does not read is left gradual, and unreported.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`helpers.py`:

```py
import pytest

@pytest.fixture
def imported() -> int:
    return 1

@pytest.fixture
def explicit() -> bytes:
    return b""

@pytest.fixture
def aliased() -> str:
    return ""

@pytest.fixture(name="named")
def _make_named() -> bool:
    return True
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def imported() -> list[int]:
    return []
```

`test_star.py`:

```py
from helpers import *

def test_it(imported) -> None:
    # the module's own fixture shadows the `conftest.py` one
    reveal_type(imported)  # revealed: int

def test_underscored(named) -> None:  # error: [unknown-fixture] "No fixture named `named` is defined"
    ...
```

`test_explicit.py`:

```py
from helpers import explicit, _make_named
from helpers import aliased as alias
from unknown_module import unknown  # error: [import-not-found]

def test_it(explicit, alias, named, unknown) -> None:
    reveal_type(explicit)  # revealed: bytes
    reveal_type(alias)  # revealed: str
    reveal_type(named)  # revealed: bool
    reveal_type(unknown)  # revealed: unknown@test_it

def test_original_name(aliased) -> None:  # error: [unknown-fixture] "No fixture named `aliased` is defined"
    ...
```

pytest takes only a fixture object for a fixture, so a name imported from where it is bound to
something that is certainly not one, such as a plain function, a class, a constant or a module, is
reported. A name bound to what a call returns may still be a fixture:

`values.py`:

```py
def plain() -> int:
    return 1

class Plain: ...

CONSTANT = 1

def make() -> object:
    return object()

computed = make()
```

`pkg/__init__.py`:

```py
```

`pkg/sub.py`:

```py
```

`test_not_fixtures.py`:

```py
from values import plain, Plain, CONSTANT, computed
from pkg import sub

def test_function(plain) -> None:  # error: [unknown-fixture] "No fixture named `plain` is defined"
    ...
def test_class(Plain) -> None:  # error: [unknown-fixture] "No fixture named `Plain` is defined"
    ...
def test_constant(CONSTANT) -> None:  # error: [unknown-fixture] "No fixture named `CONSTANT` is defined"
    ...
def test_module(sub) -> None:  # error: [unknown-fixture] "No fixture named `sub` is defined"
    ...
def test_computed(computed) -> None:  # ok
    ...
```

## An unknown fixture is reported

A parameter that resolves to no fixture — in the module, the `conftest.py` chain, or any plugin the
session registers — is reported: pytest fails such a test when it collects it. Which plugins pytest
registers is read from its own `_pytest.config` module.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`test_unknown.py`:

```py
def test_it(missing) -> None:  # error: [unknown-fixture]
    ...
```

pytest never runs what only a type checker runs, so a fixture declared under `TYPE_CHECKING` is not
one it finds:

`test_type_checking.py`:

```py
from typing import TYPE_CHECKING
import pytest

if TYPE_CHECKING:
    @pytest.fixture
    def typing_only() -> int:
        return 1

def test_it(typing_only) -> None:  # error: [unknown-fixture] "No fixture named `typing_only` is defined"
    ...
```

What the checker never reaches may still run: it reads `TYPE_CHECKING` as true, and the python
version as the configured one, which is the earliest the tests may run on. So a fixture declared
only on a branch that runs where `TYPE_CHECKING` is false, or on a later version, may exist, and its
name is left unreported. A branch for an earlier version never runs, and any other name is still
reported:

`test_runtime_only.py`:

```py
import sys
from typing import TYPE_CHECKING
import pytest

if TYPE_CHECKING:
    def declared() -> int: ...

else:
    @pytest.fixture
    def declared() -> int:
        return 1

if not TYPE_CHECKING:
    @pytest.fixture
    def runtime_only() -> int:
        return 1

if sys.version_info >= (3, 99):
    @pytest.fixture
    def later_python() -> int:
        return 1

if sys.version_info[:2] < (3, 8):
    @pytest.fixture
    def earlier_python() -> int:
        return 1

def test_runtime(declared, runtime_only, later_python) -> None:  # no diagnostic
    ...

# error: [unknown-fixture] "No fixture named `earlier_python` is defined"
def test_earlier(earlier_python) -> None: ...
def test_other(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

A function of the module or of a `conftest.py` may make a fixture it declares an attribute of the
module, such as through `globals()`, so a name that fixture may be exposed under is left unreported.
pytest names a fixture its decorator gives no name by the attribute that holds it, so such a fixture
may have any name:

`factory/conftest.py`:

```py
import pytest

def make():
    @pytest.fixture
    def inner() -> int:
        return 3

    return inner

globals()["thing"] = make()
```

`factory/test_factory.py`:

```py
def test_it(thing) -> None:  # no diagnostic
    ...
```

The name its decorator gives it narrows that down to the names it may spell:

`named/conftest.py`:

```py
import pytest

def make(scope: str):
    @pytest.fixture(name=f"_{scope}_runner")
    def runner() -> int:
        return 3

    return runner

globals()["_function_runner"] = make("function")
```

`named/test_named.py`:

```py
def test_it(_function_runner) -> None:  # no diagnostic
    ...

# error: [unknown-fixture] "No fixture named `_function_runer` is defined"
def test_misspelled(_function_runer) -> None: ...
```

A `conftest.py` or test module is read as a plugin is (see below): a fixture whose decorator gives
it a name the checker cannot read may have any name, and so may what a call gives back:

`computed/conftest.py`:

```py
import pytest

def compute() -> str:
    return "gadget"

@pytest.fixture(name=compute())
def implementation() -> int:
    return 1

def make():
    return pytest.fixture(compute, name="made")

holder = make()
```

`computed/test_computed.py`:

```py
def test_it(gadget, made) -> None:  # no diagnostic
    ...
```

pytest takes every attribute of a module that holds a fixture, however it came to hold it. What a
module writes to its own namespace is read by the name it writes, and by the fixture's own name
where the write makes the fixture:

`literal/conftest.py`:

```py
import sys
import pytest

def make() -> int:
    return 1

setattr(sys.modules[__name__], "third", pytest.fixture(make))
globals()["fourth"] = pytest.fixture(make, name="fifth")
```

`literal/test_literal.py`:

```py
def test_it(third, fifth) -> None:  # no diagnostic
    ...
def test_other(fourth) -> None:  # error: [unknown-fixture] "No fixture named `fourth` is defined"
    ...
```

A name that is not spelled out, code `exec` runs, and the names a module `__getattr__` answers for
when `__dir__` lists them may be anything:

`looped/conftest.py`:

```py
import pytest

def make() -> int:
    return 1

for name in ("first", "second"):
    globals()[name] = pytest.fixture(make)
```

`looped/test_looped.py`:

```py
def test_it(first, anything) -> None:  # no diagnostic
    ...
```

`executed/conftest.py`:

```py
import pytest

exec("executed = pytest.fixture(lambda: 1)")
```

`executed/test_executed.py`:

```py
def test_it(executed) -> None:  # no diagnostic
    ...
```

`answered/conftest.py`:

```py
import pytest

@pytest.fixture
def _answer() -> int:
    return 1

def __getattr__(name: str):
    if name == "answered":
        return _answer
    raise AttributeError(name)

def __dir__() -> list[str]:
    return ["answered", "_answer"]
```

`answered/test_answered.py`:

```py
def test_it(answered) -> None:  # no diagnostic
    ...
```

## A fixture's requests resolve against the test that asks for it

pytest looks a fixture's own requests up from the test that asks for the fixture, so a `conftest.py`
fixture may request a fixture that only a test module below it declares, or a name a test below it
parametrizes. Such a request is reported only when no module whose tests may ask for the fixture
could give it the name.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/mark/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/mark/structures.pyi`:

```pyi
from typing import Any, TypeVar, overload

Markable = TypeVar("Markable")

class MarkDecorator:
    @overload
    def __call__(self, arg: Markable) -> Markable: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

A `conftest.py` fixture serves every test module below its directory:

`tests/conftest.py`:

```py
import pytest

@pytest.fixture
def needs_local(local_only) -> int:  # ok
    return 1

@pytest.fixture
def needs_parametrized(parametrized) -> int:  # ok
    return 1

@pytest.fixture
def needs_nothing(defined_nowhere) -> int:  # error: [unknown-fixture] "No fixture named `defined_nowhere` is defined"
    return 1
```

`tests/test_below.py`:

```py
import pytest

@pytest.fixture
def local_only() -> int:
    return 1

def pytest_generate_tests(metafunc):
    if "parametrized" in metafunc.fixturenames:
        metafunc.parametrize("parametrized", [1])
```

A test module elsewhere does not see the fixture, so what it declares does not help, unless it holds
the fixture too:

`tests/sub/conftest.py`:

```py
import pytest

@pytest.fixture
def needs_sibling(sibling_only) -> int:  # error: [unknown-fixture] "No fixture named `sibling_only` is defined"
    return 1

@pytest.fixture
def needs_importer(importer_only) -> int:  # ok
    return 1
```

`other/test_sibling.py`:

```py
import pytest

@pytest.fixture
def sibling_only() -> int:
    return 1
```

`other/test_importer.py`:

```py
import pytest

from tests.sub.conftest import needs_importer

@pytest.fixture
def importer_only() -> int:
    return 1
```

A test module's fixture serves the tests of that module, and a class's fixture the tests of the
classes that inherit it, wherever they are:

`test_module.py`:

```py
import pytest

@pytest.fixture
def needs_class(from_class) -> int:  # ok
    return 1

@pytest.fixture
def needs_missing(missing_everywhere) -> int:  # error: [unknown-fixture] "No fixture named `missing_everywhere` is defined"
    return 1

class TestClass:
    @pytest.fixture
    def from_class(self) -> int:
        return 1

class Base:
    @pytest.fixture
    def needs_subclass(self, from_subclass) -> int:  # ok
        return 1

    @pytest.fixture
    def needs_unrelated(self, from_unrelated) -> int:  # error: [unknown-fixture] "No fixture named `from_unrelated` is defined"
        return 1

class TestUnrelated:
    @pytest.fixture
    def from_unrelated(self) -> int:
        return 1
```

`other/test_subclass.py`:

```py
import pytest

from test_module import Base

class TestSub(Base):
    @pytest.fixture
    def from_subclass(self) -> int:
        return 1
```

A `pytestmark` gives the tests it marks the names its `parametrize` marks spell, and no others:

`test_marked.py`:

```py
import pytest

@pytest.fixture
def needs_marked(marked) -> int:  # ok
    return 1

@pytest.fixture
def needs_typo(markd) -> int:  # error: [unknown-fixture] "No fixture named `markd` is defined"
    return 1

class TestMarked:
    pytestmark = [pytest.mark.parametrize("marked", [1])]
```

Whatever gives a test the fixture's own name shadows the fixture, so it never answers the fixture's
request for that name:

`test_own_name.py`:

```py
import pytest

@pytest.fixture
def own(own) -> int:  # error: [unknown-fixture] "No fixture named `own` is defined"
    return 1

class TestShadow:
    @pytest.fixture
    def own(self) -> int:
        return 1
```

A module whose test method has a decorator and no return annotation is searched like any other,
though the method's type depends on its body, and its body on whether it is a test:

`inferred/conftest.py`:

```py
import pytest

@pytest.fixture
def needs_unknown(unknown):  # error: [unknown-fixture] "No fixture named `unknown` is defined"
    return unknown
```

`inferred/test_inferred.py`:

```py
import pytest

def test_needs(needs_unknown):
    pass

class TestDecorated:
    @pytest.mark.parametrize("value", [1])
    def test_decorated(self, value):
        pass
```

## The receiver of a fixture method is not a request

pytest asks the fixtures for the parameters it can pass by keyword and that have no default. It
reads a fixture method off an instance of its class, bound, so the receiver is not one of them; a
`staticmethod` has none, and a `staticmethod` above the fixture decorator gives back the fixture
unbound. A positional-only parameter is never asked for. A function at module level is never bound,
so its `self` is an ordinary request.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition:
    def __call__(self, *args: Any, **kwargs: Any) -> Any: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`test_receivers.py`:

```py
import pytest

@pytest.fixture
def number() -> int:
    return 1

class TestFixtures:
    @pytest.fixture
    def bound(self, number) -> str:  # ok
        reveal_type(number)  # revealed: int
        return ""

    @pytest.fixture
    @classmethod
    def on_class(cls, number) -> str:  # ok
        return ""

    @pytest.fixture
    @staticmethod
    def unbound(number, missing) -> str:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        return ""

    @staticmethod
    @pytest.fixture
    def unbound_fixture(self) -> str:  # error: [unknown-fixture] "No fixture named `self` is defined"
        return ""

@pytest.fixture
def module_level(self) -> str:  # error: [unknown-fixture] "No fixture named `self` is defined"
    return ""

def test_module_level(self) -> None:  # error: [unknown-fixture] "No fixture named `self` is defined"
    ...
def test_positional_only(missing, /) -> None:  # ok
    ...
```

## The mocks `mock.patch` passes are not requests

A `unittest.mock` patch decorator whose `new` is left out passes the test the mock it makes, ahead
of the arguments pytest passes, and pytest leaves that many parameters out of its requests. The
other parameters are resolved as usual.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`test_patched.py`:

```py
import os
import pytest
from unittest.mock import patch

@pytest.fixture
def number() -> int:
    return 1

@patch("os.getcwd")
def test_patched(getcwd, number, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    reveal_type(number)  # revealed: int

@patch.object(os, "getcwd")
@patch("os.listdir")
def test_stacked(listdir, getcwd, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

A patch given a `new` passes nothing. The stubs leave the `mock.DEFAULT` sentinel dynamic, so a
`new` that may be the sentinel leaves the count unknown, and every parameter unreported.

`test_given_new.py`:

```py
from unittest import mock
from unittest.mock import patch

@patch("os.getcwd", "/")
def test_replaced(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
@patch("os.getcwd", new=mock.DEFAULT)
def test_default(getcwd) -> None:  # ok
    ...
```

`patch.dict` passes nothing, and `patch.multiple` passes the mocks it makes by keyword, so pytest
still asks a fixture for their names.

`test_dict_and_multiple.py`:

```py
from unittest import mock
from unittest.mock import patch

@patch.dict("os.environ", {})
@patch("os.getcwd")
def test_dict(getcwd, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
@patch.multiple("os", getcwd=mock.DEFAULT)
def test_multiple(getcwd) -> None:  # error: [unknown-fixture] "No fixture named `getcwd` is defined"
    ...
```

## A decorator that may change the signature leaves every parameter unreported

pytest reads the signature of the function a decorator gives back. A decorator whose type says it
gives back the very function it is applied to leaves that signature as it is, so the parameters are
resolved as usual; any other may give back a function with other parameters, as hypothesis' `given`
does, and then no parameter is resolved.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`test_decorated.py`:

```py
import pytest
from typing import Callable, TypeVar
from unittest.mock import patch

F = TypeVar("F")

@pytest.fixture
def number() -> int:
    return 1

def passthrough(function):
    return function

def identity(function: F) -> F:
    return function

def replace(function: Callable[..., object]) -> Callable[..., object]:
    return function

@passthrough
def test_passthrough(number, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    reveal_type(number)  # revealed: int

@identity
def test_identity(number, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    reveal_type(number)  # revealed: int

@replace
def test_replaced(number, missing) -> None:  # ok
    reveal_type(number)  # revealed: number@test_replaced
```

A patch gives back another function, so a decorator above one is not known to give back the function
it wraps.

`test_decorator_order.py`:

```py
from typing import TypeVar
from unittest.mock import patch

F = TypeVar("F")

def identity(function: F) -> F:
    return function

@patch("os.getcwd")
@identity
def test_patch_over_identity(getcwd, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
@identity
@patch("os.getcwd")
def test_identity_over_patch(getcwd, missing) -> None:  # ok
    ...
```

## Test methods of a test class

pytest collects the `test*` methods of a `Test*` class that has no `__init__` or `__new__` of its
own. It asks the fixtures for their parameters as for a function's, less the first one it takes,
which is the receiver of a method or the `cls` of a `classmethod`; a `staticmethod` has none. A
request resolves through the class, its bases, and the classes it is nested in, before the module.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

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

    @staticmethod
    def test_static(number, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        reveal_type(number)  # revealed: int

    @classmethod
    def test_class(cls, number) -> None:  # ok
        reveal_type(number)  # revealed: int

class TestDerived(TestGroup):
    def test_inherited(self, text) -> None:
        reveal_type(text)  # revealed: str

class TestOuter:
    @pytest.fixture
    def outer(self) -> bytes:
        return b""

    class TestInner:
        def test_inner(self, outer) -> None:
            reveal_type(outer)  # revealed: bytes
```

The first name pytest takes from a method is dropped even when it is not the receiver.

`test_variadic.py`:

```py
class TestVariadic:
    def test_variadic(*args, receiver, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        ...
```

A method of a class pytest does not collect is not a test.

`test_not_collected.py`:

```py
class Helper:
    def test_helper(self, missing) -> None:  # ok
        ...

class TestWithInit:
    def __init__(self) -> None: ...
    def test_not_collected(self, missing) -> None:  # ok
        ...
```

## The configuration names the tests pytest collects

pytest collects tests from the modules its `python_files` patterns match, from the classes whose
names start with one of its `python_classes` or match one that is a pattern, and the functions named
so by `python_functions`. They are read from the configuration file, as pytest reads it:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
python_files = ["check_*.py"]
python_classes = ["Check", "*Suite"]
python_functions = ["check_*"]
```

`check_things.py`:

```py
from typing import reveal_type
import pytest

@pytest.fixture
def number() -> int:
    return 1

def check_function(number, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    reveal_type(number)  # revealed: int

def test_not_named(missing) -> None:  # no diagnostic
    ...

class CheckGroup:
    def check_method(self, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        ...

class UserSuite:
    def check_method(self, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        ...

class TestNotNamed:
    def check_method(self, missing) -> None:  # no diagnostic
        ...
```

`test_not_named.py`:

```py
def test_it(missing) -> None:  # no diagnostic
    ...
```

## The configuration bounds where pytest looks for tests

A test pytest collects again in another test module, through a class that module imports, takes what
that module gives it too. A module pytest does not look in, run from the directory of its
configuration file, collects nothing.

### `norecursedirs`

pytest leaves out the directories its `norecursedirs` names:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
norecursedirs = ["skipped"]
```

`test_base.py`:

```py
from typing import reveal_type
import pytest

@pytest.fixture
def impl() -> int:
    return 1

class TestBase:
    def test_impl(self, impl) -> None:
        reveal_type(impl)  # revealed: int
```

`skipped/test_again.py`:

```py
import pytest
from test_base import TestBase

@pytest.fixture
def impl() -> str:
    return ""
```

### `testpaths`

Run from that directory with no path given, pytest looks only in the `testpaths` that exist:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
testpaths = ["tests"]
```

`tests/test_base.py`:

```py
from typing import reveal_type
import pytest

@pytest.fixture
def impl() -> int:
    return 1

class TestBase:
    def test_impl(self, impl) -> None:
        reveal_type(impl)  # revealed: int
```

`other/test_again.py`:

```py
import pytest
from tests.test_base import TestBase

@pytest.fixture
def impl() -> str:
    return ""
```

## A class may hold fixtures its body does not show

A base's `__init_subclass__` and a metaclass other than `type` run when the class is made, and may
give it fixtures of any name, as may a class body that writes to its namespace through `locals()`. A
request a test of such a class makes that its hierarchy does not answer is left unreported.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`bases.py`:

```py
import pytest

class Registering:
    def __init_subclass__(cls, **kwargs: object) -> None:
        super().__init_subclass__()
        cls.added = pytest.fixture(lambda self: 1)

class Meta(type):
    def __new__(mcs, name: str, bases: tuple[type, ...], namespace: dict[str, object]):
        namespace["from_meta"] = pytest.fixture(lambda self: 1)
        return super().__new__(mcs, name, bases, namespace)

class WithMeta(metaclass=Meta): ...
```

`test_classes.py`:

```py
import pytest
from bases import Registering, WithMeta

@pytest.fixture
def existing() -> int:
    return 1

class TestRegistered(Registering):
    def test_it(self, added) -> None:  # no diagnostic
        ...

class TestMeta(WithMeta):
    def test_it(self, from_meta) -> None:  # no diagnostic
        ...

class TestLocals:
    locals()["alias"] = existing

    def test_it(self, alias) -> None:  # no diagnostic
        ...

class TestPlain:
    def test_it(self, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        ...
```

## A class attribute is read through the descriptor protocol

pytest reads a class's attributes from the class, so a descriptor's `__get__` decides what the
attribute holds, a `staticmethod` of a fixture among them. With pytest 8.4 or later the type it
gives back decides whether that may be a fixture:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition:
    def __call__(self, *args: Any, **kwargs: Any) -> Any: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`test_descriptors.py`:

```py
import pytest

@pytest.fixture
def _inner() -> int:
    return 1

class Descriptor:
    def __get__(self, instance: object, owner: object):
        return _inner

class Plain: ...

class TestDescriptor:
    via_descriptor = Descriptor()

    def test_it(self, via_descriptor) -> None:  # no diagnostic
        ...

class TestStatic:
    via_static = staticmethod(_inner)

    def test_it(self, via_static) -> None:  # no diagnostic
        ...

class TestPlain:
    value = Plain()

    def test_it(self, value) -> None:  # error: [unknown-fixture] "No fixture named `value` is defined"
        ...
```

## A test class's marks and hook may supply arguments

A `parametrize` mark on a test class, or on one of its bases, supplies its names to every test
method, and a class's `pytestmark` or `pytest_generate_tests` method may supply any. A class
decorator other than a mark may wrap the methods, as a class-level `mock.patch` does.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/mark/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/mark/structures.pyi`:

```pyi
from typing import Any, TypeVar, overload

Markable = TypeVar("Markable")

class MarkDecorator:
    @overload
    def __call__(self, arg: Markable) -> Markable: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`test_class_marks.py`:

```py
import pytest
from unittest.mock import patch

@pytest.mark.parametrize("value", [1])
class TestParametrized:
    def test_it(self, value, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        ...

class TestDerived(TestParametrized):
    def test_derived(self, value) -> None:  # ok
        ...

class TestMarked:
    pytestmark = [pytest.mark.parametrize("value", [1])]

    def test_it(self, value) -> None:  # ok
        ...

class TestGenerated:
    def pytest_generate_tests(self, metafunc):
        metafunc.parametrize("value", [1])

    def test_it(self, value) -> None:  # ok
        ...
    def test_other(self, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        ...

@patch("os.getcwd")
class TestPatched:
    def test_it(self, getcwd) -> None:  # ok
        ...
```

## Unannotated parameters take the fixture's type

An unannotated parameter is bound by pytest to the fixture of the same name, so the body sees that
fixture's provided type — including through a rename, a yield fixture's unwrapping, and the
`conftest.py` chain. A name that resolves to no fixture stays gradual, as does one whose fixture has
no derivable type.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def from_conftest() -> bytes:
    return b""
```

`test_unannotated.py`:

```py
import pytest
from typing import Iterator

@pytest.fixture
def number() -> int:
    return 1

@pytest.fixture(name="renamed")
def _make_text() -> str:
    return "x"

@pytest.fixture
def yielded() -> Iterator[bool]:
    yield True

@pytest.fixture
def untyped():
    return object()

def test_it(number, renamed, yielded, from_conftest, untyped, missing) -> None:  # error: [unknown-fixture]
    reveal_type(number)  # revealed: int
    reveal_type(renamed)  # revealed: str
    reveal_type(yielded)  # revealed: bool
    reveal_type(from_conftest)  # revealed: bytes
    reveal_type(untyped)  # revealed: object
    reveal_type(missing)  # revealed: missing@test_it
```

## A fixture's own parameters take fixture types

Fixtures request fixtures the same way tests do, so an unannotated parameter of a `@pytest.fixture`
function is typed from the registry too — including when the fixture it requests is defined later in
the module.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_chained.py`:

```py
import pytest

@pytest.fixture
def outer(inner) -> str:
    reveal_type(inner)  # revealed: int
    return str(inner)

@pytest.fixture
def inner() -> int:
    return 1

def test_it(outer) -> None:
    reveal_type(outer)  # revealed: str
```

## A fixture's requests take what the tests that use it are given

pytest looks a fixture's requests up from the test that uses the fixture, not from where the fixture
is declared. A parameter of a fixture is typed by what every test that may use the fixture would
give it: a fixture that overrides the one the declaration sees, for a test that sees the override,
widens the type, and a test that may pass the name some other way leaves it unknown. A test that
does not use the fixture does not count.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/mark/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/mark/structures.pyi`:

```pyi
from typing import Any, TypeVar, overload

Markable = TypeVar("Markable")

class MarkDecorator:
    @overload
    def __call__(self, arg: Markable) -> Markable: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

The only test that uses `client` sees a `backend` that overrides the `conftest.py` one, so that is
what `client` is given:

`overridden/conftest.py`:

```py
import pytest

@pytest.fixture
def backend() -> int:
    return 1

@pytest.fixture
def client(backend) -> None:
    reveal_type(backend)  # revealed: str

@pytest.fixture
def annotated_client(backend: str) -> None:  # ok
    pass
```

`overridden/test_overridden.py`:

```py
import pytest

@pytest.fixture
def backend() -> str:
    return ""

def test_client(client, annotated_client) -> None: ...
```

A test that does not see the override is given the `conftest.py` fixture:

`widened/conftest.py`:

```py
import pytest

@pytest.fixture
def backend() -> int:
    return 1

@pytest.fixture
def client(backend) -> None:
    reveal_type(backend)  # revealed: int | str
```

`widened/test_widened.py`:

```py
import pytest

@pytest.fixture
def backend() -> str:
    return ""

def test_client(client) -> None: ...
```

`widened/test_plain.py`:

```py
def test_client(client) -> None: ...
```

A test module that overrides `backend` but uses nothing that asks for it changes nothing:

`unused/conftest.py`:

```py
import pytest

@pytest.fixture
def backend() -> int:
    return 1

@pytest.fixture
def client(backend) -> None:
    reveal_type(backend)  # revealed: int
```

`unused/test_unused_override.py`:

```py
import pytest

@pytest.fixture
def backend() -> str:
    return ""

def test_backend(backend) -> None: ...
```

`unused/test_plain.py`:

```py
def test_client(client) -> None: ...
```

A class's fixture overrides the module's for the tests of the class:

`test_class_override.py`:

```py
import pytest

@pytest.fixture
def backend() -> int:
    return 1

@pytest.fixture
def client(backend) -> None:
    reveal_type(backend)  # revealed: str

class TestClient:
    @pytest.fixture
    def backend(self) -> str:
        return ""

    def test_client(self, client) -> None: ...
```

A name a test's mark or its module's `pytest_generate_tests` parametrizes directly is passed to the
fixtures it uses too, as whatever the parametrization holds:

`test_parametrized.py`:

```py
import pytest

@pytest.fixture
def backend() -> int:
    return 1

@pytest.fixture
def client(backend) -> None:
    reveal_type(backend)  # revealed: backend@client

@pytest.mark.parametrize("backend", [""])
def test_client(client) -> None: ...
```

`generated/conftest.py`:

```py
import pytest

@pytest.fixture
def backend() -> int:
    return 1

@pytest.fixture
def client(backend) -> None:
    reveal_type(backend)  # revealed: backend@client
```

`generated/test_generated.py`:

```py
def pytest_generate_tests(metafunc):
    if "client" in metafunc.fixturenames:
        metafunc.parametrize("backend", [""])

def test_client(client) -> None: ...
```

## A test collected under several nodes takes what each gives it

pytest collects a test method again under every test class that inherits it, and a test function or
class again in every test module that holds it, imported or not. It looks the test's requests up
from each, so a parameter is typed by what any of them gives it.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`TestStr::test_impl` is given the `str` its class overrides `impl` with:

`test_inherited.py`:

```py
import pytest

class TestBase:
    @pytest.fixture
    def impl(self) -> int:
        return 1

    def test_impl(self, impl) -> None:
        reveal_type(impl)  # revealed: int | str

class TestStr(TestBase):
    @pytest.fixture
    def impl(self) -> str:
        return ""
```

A test module that imports a test class or a test function collects it again, with its own fixtures:

`test_defining.py`:

```py
import pytest

@pytest.fixture
def value() -> int:
    return 1

class TestShared:
    def test_method(self, value) -> None:
        reveal_type(value)  # revealed: int | str

def test_function(value) -> None:
    reveal_type(value)  # revealed: int | str
```

`test_importing.py`:

```py
import pytest

from test_defining import TestShared, test_function

@pytest.fixture
def value() -> str:
    return ""
```

A request no fixture answers under one of those nodes fails the test pytest collects there, though
it resolves under another. It is reported, naming where:

`test_abstract.py`:

```py
import pytest

class TestAbstract:
    # snapshot: unknown-fixture
    def test_impl(self, only_in_subclass) -> None: ...

class TestConcrete(TestAbstract):
    @pytest.fixture
    def only_in_subclass(self) -> int:
        return 1
```

```snapshot
error[unknown-fixture]: No fixture named `only_in_subclass` is defined for the test collected under `TestAbstract`
 --> src/test_abstract.py:5:25
  |
3 | class TestAbstract:
  |       ------------ the test is collected under this class
4 |     # snapshot: unknown-fixture
5 |     def test_impl(self, only_in_subclass) -> None: ...
  |                         ^^^^^^^^^^^^^^^^
```

A value the checker cannot see into, such as a base class it cannot resolve, holds only what it
cannot see, as `Any` does everywhere else. It is never taken to hold one of the project's tests, so
it changes nothing for the tests of other modules:

`conftest.py`:

```py
import pytest

@pytest.fixture
def user() -> str:
    return ""
```

`test_legacy.py`:

```py
from some_unresolved_lib import LegacyBase  # error: [import-not-found]

class TestLegacy(LegacyBase):
    def test_legacy(self) -> None: ...
```

`test_plain.py`:

```py
def test_user(user) -> None:
    reveal_type(user)  # revealed: str

def test_typo(usr) -> None: ...  # error: [unknown-fixture] "No fixture named `usr` is defined"
```

## What a project fixture provides

pytest passes on what a fixture's function returns, or for a generator function, what it first
yields. So a fixture that returns an iterator provides the iterator. A decorator below the fixture's
decides what the fixture calls, so the function's annotation no longer says.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`test_provides.py`:

```py
from contextlib import contextmanager
from typing import Generator, Iterator
import pytest

@pytest.fixture
def yielded() -> Iterator[int]:
    yield 1

@pytest.fixture
def returned() -> Iterator[int]:
    return iter([1, 2])

@pytest.fixture
@contextmanager
def decorated() -> Generator[int]:
    yield 1

def test_it(yielded, returned, decorated) -> None:
    reveal_type(yielded)  # revealed: int
    reveal_type(returned)  # revealed: Iterator[int]
    reveal_type(decorated)  # revealed: decorated@test_it

class TestMethods:
    @pytest.fixture
    @contextmanager
    def decorated_method(self) -> Generator[int]:
        yield 1

    def test_it(self, decorated_method) -> None:
        reveal_type(decorated_method)  # revealed: decorated_method@test_it
```

Nothing solves a fixture's own type variables when pytest calls it, so they are unknown:

`test_generic.py`:

```py
from typing import TypeVar
import pytest

T = TypeVar("T")

@pytest.fixture
def generic() -> list[T]:
    return []

@pytest.fixture
def anything() -> T:
    raise NotImplementedError

def test_it(generic, anything) -> None:
    reveal_type(generic)  # revealed: list[Unknown]
    generic.append(1)  # ok
    reveal_type(anything)  # revealed: anything@test_it
```

## Asynchronous fixtures

A fixture declared with `async def` provides what pytest-asyncio awaits from it, when that plugin is
known to run it.

### Without a plugin to run it, an asynchronous fixture provides nothing known

pytest itself does not run a coroutine function or an asynchronous generator function as a fixture:
it fails the test that requests one. A plugin such as pytest-asyncio runs it instead, and passes on
what it awaits, so with no plugin to do that the parameter is left gradual.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`test_unawaited.py`:

```py
from typing import AsyncIterator
import pytest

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

### pytest-asyncio in auto mode awaits every asynchronous fixture

With `asyncio_mode = auto`, pytest-asyncio runs every fixture whose function is a coroutine function
or an asynchronous generator function, and the test receives what the fixture returns or first
yields.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_asyncio/__init__.py`:

```py
from .plugin import fixture as fixture
```

`/.venv/<path-to-site-packages>/pytest_asyncio/plugin.py`:

```py
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

@overload
def fixture(fixture_function: F, *, scope: str = ..., name: str | None = None) -> F: ...
@overload
def fixture(fixture_function: None = None, *, scope: str = ..., name: str | None = None) -> Callable[[F], F]: ...
def fixture(fixture_function: Any = None, **kwargs: Any) -> Any:
    return fixture_function
```

`/.venv/<path-to-site-packages>/pytest_asyncio-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
asyncio = pytest_asyncio.plugin
```

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
asyncio_mode = "auto"
```

`conftest.py`:

```py
import pytest

@pytest.fixture
async def from_conftest() -> bytes:
    return b""
```

`test_auto.py`:

```py
from typing import AsyncIterator
import pytest

@pytest.fixture
async def returned() -> int:
    return 1

@pytest.fixture
async def yielded() -> AsyncIterator[str]:
    yield ""

@pytest.fixture
async def untyped():
    return 1

def test_it(returned, yielded, from_conftest, untyped) -> None:
    reveal_type(returned)  # revealed: int
    reveal_type(yielded)  # revealed: str
    reveal_type(from_conftest)  # revealed: bytes
    reveal_type(untyped)  # revealed: Literal[1]

# error: [invalid-fixture-type] "Fixture `returned` provides `int`, but the parameter is annotated `str`"
def test_annotated(returned: str) -> None: ...
```

### In strict mode pytest-asyncio awaits only the fixtures it declares

`pytest_asyncio.fixture` declares a pytest fixture and marks it for pytest-asyncio, which runs a
fixture so marked in every mode. In strict mode, its default, it runs no other.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_asyncio/__init__.py`:

```py
from .plugin import fixture as fixture
```

`/.venv/<path-to-site-packages>/pytest_asyncio/plugin.py`:

```py
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

@overload
def fixture(fixture_function: F, *, scope: str = ..., name: str | None = None) -> F: ...
@overload
def fixture(fixture_function: None = None, *, scope: str = ..., name: str | None = None) -> Callable[[F], F]: ...
def fixture(fixture_function: Any = None, **kwargs: Any) -> Any:
    return fixture_function
```

`/.venv/<path-to-site-packages>/pytest_asyncio-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
asyncio = pytest_asyncio.plugin
```

`test_strict.py`:

```py
import pytest
import pytest_asyncio

@pytest_asyncio.fixture
async def declared() -> int:
    return 1

@pytest_asyncio.fixture(name="renamed")
async def _make_text() -> str:
    return ""

@pytest.fixture
async def plain() -> int:
    return 1

def test_it(declared, renamed, plain) -> None:
    reveal_type(declared)  # revealed: int
    reveal_type(renamed)  # revealed: str
    reveal_type(plain)  # revealed: plain@test_it
```

### A fixture pytest-asyncio declares is still a fixture without the plugin

`pytest_asyncio.fixture` applies `pytest.fixture`, so the fixture exists even when pytest-asyncio is
not registered, but nothing awaits it.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_asyncio/__init__.py`:

```py
from .plugin import fixture as fixture
```

`/.venv/<path-to-site-packages>/pytest_asyncio/plugin.py`:

```py
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

@overload
def fixture(fixture_function: F, *, scope: str = ..., name: str | None = None) -> F: ...
@overload
def fixture(fixture_function: None = None, *, scope: str = ..., name: str | None = None) -> Callable[[F], F]: ...
def fixture(fixture_function: Any = None, **kwargs: Any) -> Any:
    return fixture_function
```

`/.venv/<path-to-site-packages>/pytest_asyncio-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
asyncio = pytest_asyncio.plugin
```

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
addopts = "-p no:asyncio"
```

`test_blocked_declared.py`:

```py
import pytest_asyncio

@pytest_asyncio.fixture(name="renamed")
async def _make_text() -> str:
    return ""

@pytest_asyncio.fixture
def synchronous() -> int:
    return 1

def test_it(renamed, synchronous) -> None:
    reveal_type(renamed)  # revealed: renamed@test_it
    reveal_type(synchronous)  # revealed: int
```

### The mode can come from `addopts`

The `--asyncio-mode` option outranks the `asyncio_mode` one, and `addopts` can give it.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_asyncio/__init__.py`:

```py
from .plugin import fixture as fixture
```

`/.venv/<path-to-site-packages>/pytest_asyncio/plugin.py`:

```py
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

@overload
def fixture(fixture_function: F, *, scope: str = ..., name: str | None = None) -> F: ...
@overload
def fixture(fixture_function: None = None, *, scope: str = ..., name: str | None = None) -> Callable[[F], F]: ...
def fixture(fixture_function: Any = None, **kwargs: Any) -> Any:
    return fixture_function
```

`/.venv/<path-to-site-packages>/pytest_asyncio-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
asyncio = pytest_asyncio.plugin
```

`pytest.ini`:

```text
[pytest]
asyncio_mode = strict
addopts = --asyncio-mode=auto
```

`test_addopts.py`:

```py
import pytest

@pytest.fixture
async def returned() -> int:
    return 1

def test_it(returned) -> None:
    reveal_type(returned)  # revealed: int
```

### An override in `addopts` that changes the mode depends on pytest's version

pytest 9.2 applies an `-o asyncio_mode=...` in `addopts` to the configuration's options, while
earlier versions apply only the command line's. Which version runs the tests is not recorded, so a
mode such an override changes is not known.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_asyncio/__init__.py`:

```py
from .plugin import fixture as fixture
```

`/.venv/<path-to-site-packages>/pytest_asyncio/plugin.py`:

```py
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

@overload
def fixture(fixture_function: F, *, scope: str = ..., name: str | None = None) -> F: ...
@overload
def fixture(fixture_function: None = None, *, scope: str = ..., name: str | None = None) -> Callable[[F], F]: ...
def fixture(fixture_function: Any = None, **kwargs: Any) -> Any:
    return fixture_function
```

`/.venv/<path-to-site-packages>/pytest_asyncio-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
asyncio = pytest_asyncio.plugin
```

`pytest.ini`:

```text
[pytest]
addopts = -o asyncio_mode=auto
```

`test_override.py`:

```py
import pytest

@pytest.fixture
async def returned() -> int:
    return 1

def test_it(returned) -> None:
    reveal_type(returned)  # revealed: returned@test_it
```

### `-p no:asyncio` leaves asynchronous fixtures to pytest

A blocked pytest-asyncio runs no fixture, whatever its mode.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_asyncio/__init__.py`:

```py
from .plugin import fixture as fixture
```

`/.venv/<path-to-site-packages>/pytest_asyncio/plugin.py`:

```py
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

@overload
def fixture(fixture_function: F, *, scope: str = ..., name: str | None = None) -> F: ...
@overload
def fixture(fixture_function: None = None, *, scope: str = ..., name: str | None = None) -> Callable[[F], F]: ...
def fixture(fixture_function: Any = None, **kwargs: Any) -> Any:
    return fixture_function
```

`/.venv/<path-to-site-packages>/pytest_asyncio-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
asyncio = pytest_asyncio.plugin
```

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
asyncio_mode = "auto"
addopts = "-p no:asyncio"
```

`test_blocked.py`:

```py
import pytest

@pytest.fixture
async def returned() -> int:
    return 1

def test_it(returned) -> None:
    reveal_type(returned)  # revealed: returned@test_it
```

### Another `pytest_fixture_setup` may set an asynchronous fixture up in its place

pytest-asyncio sets its fixtures up through the `pytest_fixture_setup` hook, which a `conftest.py`
or another plugin can implement too, and set a fixture up otherwise.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_asyncio/__init__.py`:

```py
from .plugin import fixture as fixture
```

`/.venv/<path-to-site-packages>/pytest_asyncio/plugin.py`:

```py
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

@overload
def fixture(fixture_function: F, *, scope: str = ..., name: str | None = None) -> F: ...
@overload
def fixture(fixture_function: None = None, *, scope: str = ..., name: str | None = None) -> Callable[[F], F]: ...
def fixture(fixture_function: Any = None, **kwargs: Any) -> Any:
    return fixture_function
```

`/.venv/<path-to-site-packages>/pytest_asyncio-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
asyncio = pytest_asyncio.plugin
```

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
asyncio_mode = "auto"
```

`conftest.py`:

```py
def pytest_fixture_setup(fixturedef, request):
    return None
```

`test_other_hook.py`:

```py
import pytest

@pytest.fixture
async def returned() -> int:
    return 1

@pytest.fixture
def synchronous() -> int:
    return 1

def test_it(returned, synchronous) -> None:
    reveal_type(returned)  # revealed: returned@test_it
    reveal_type(synchronous)  # revealed: int
```

### anyio's `pytest_fixture_setup` passes what it awaits

anyio's plugin implements `pytest_fixture_setup` too. It takes over an asynchronous fixture of a
test whose fixtures include `anyio_backend`, and passes what it awaits from the fixture, as
pytest-asyncio does, so the fixture provides the same value whichever of the two sets it up.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_asyncio/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/pytest_asyncio/plugin.py`:

```py
```

`/.venv/<path-to-site-packages>/pytest_asyncio-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
asyncio = pytest_asyncio.plugin
```

`/.venv/<path-to-site-packages>/anyio/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/anyio/pytest_plugin.py`:

```py
def pytest_fixture_setup(fixturedef, request):
    return (yield)
```

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
asyncio_mode = "auto"
```

`/.venv/<path-to-site-packages>/anyio-4.16.0.dist-info/entry_points.txt`:

```text
[pytest11]
anyio = anyio.pytest_plugin
```

`test_anyio.py`:

```py
import pytest

@pytest.fixture
async def returned() -> int:
    return 1

def test_it(returned) -> None:
    reveal_type(returned)  # revealed: int
```

### Another plugin under anyio's name may set an asynchronous fixture up in its place

anyio's plugin is recognised by the module pytest loads, not by the name of its entry point.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_asyncio/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/pytest_asyncio/plugin.py`:

```py
```

`/.venv/<path-to-site-packages>/pytest_asyncio-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
asyncio = pytest_asyncio.plugin
```

`/.venv/<path-to-site-packages>/anyio/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/anyio/pytest_plugin.py`:

```py
def pytest_fixture_setup(fixturedef, request):
    return (yield)
```

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
asyncio_mode = "auto"
```

`/.venv/<path-to-site-packages>/hooks/__init__.py`:

```py
def pytest_fixture_setup(fixturedef, request):
    return None
```

`/.venv/<path-to-site-packages>/hooks-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
anyio = hooks
```

`test_renamed.py`:

```py
import pytest

@pytest.fixture
async def returned() -> int:
    return 1

def test_it(returned) -> None:
    reveal_type(returned)  # revealed: returned@test_it
```

## Parametrized names are arguments, not fixtures

`@pytest.mark.parametrize` supplies a name from its value rows rather than from the fixture
registry, so a parametrized parameter is not fixture-typed even when a fixture of that name exists.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/mark/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/mark/structures.pyi`:

```pyi
from typing import Any

class MarkDecorator:
    def __call__(self, *args: Any, **kwargs: Any) -> Any: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_parametrized.py`:

```py
import pytest

@pytest.fixture
def value() -> int:
    return 1

@pytest.mark.parametrize("value", ["a", "b"])  # error: [dynamic-function-decorator-return] "Decorator returns `Any`"
def test_it(value) -> None:
    # supplied by the marker, so the same-named fixture does not apply
    reveal_type(value)  # revealed: value@test_it

@pytest.mark.parametrize("other", ["a", "b"])  # error: [dynamic-function-decorator-return] "Decorator returns `Any`"
def test_mixed(other, value) -> None:
    reveal_type(other)  # revealed: other@test_mixed
    reveal_type(value)  # revealed: int
```

pytest gives a name parametrized directly a fixture of its own, which it finds before any other, so
the same holds of a name a `pytest_generate_tests` hook or a `pytestmark` parametrizes, wherever the
fixture it shadows is declared:

`test_hook.py`:

```py
import pytest

@pytest.fixture
def value() -> int:
    return 1

def pytest_generate_tests(metafunc):
    if "value" in metafunc.fixturenames:
        metafunc.parametrize("value", ["a"])

def test_it(value) -> None:
    reveal_type(value)  # revealed: value@test_it
```

`test_pytestmark.py`:

```py
import pytest

pytestmark = pytest.mark.parametrize("value", ["a"])

@pytest.fixture
def value() -> int:
    return 1

def test_it(value) -> None:
    reveal_type(value)  # revealed: value@test_it
```

`test_class_hook.py`:

```py
import pytest

class TestHook:
    @pytest.fixture
    def value(self) -> int:
        return 1

    def pytest_generate_tests(self, metafunc):
        metafunc.parametrize("value", ["a"])

    def test_it(self, value) -> None:
        reveal_type(value)  # revealed: value@test_it
```

`hooked/conftest.py`:

```py
import pytest

@pytest.fixture
def value() -> int:
    return 1

def pytest_generate_tests(metafunc):
    if "value" in metafunc.fixturenames:
        metafunc.parametrize("value", ["a"])
```

`hooked/test_conftest_hook.py`:

```py
def test_it(value) -> None:
    reveal_type(value)  # revealed: value@test_it
```

## An indirectly parametrized name takes its fixture's type

A name `parametrize` passes indirectly goes to the fixture of that name as `request.param`, and the
test receives what that fixture provides. `indirect=True` passes every name so, and a list or tuple
passes the names it holds. pytest iterates a string too, so a string passes each of its characters
as a name. A name passed indirectly needs a fixture, and one whose `indirect` is not known is left
gradual.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/mark/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/mark/structures.pyi`:

```pyi
from typing import Any

class MarkDecorator:
    def __call__(self, *args: Any, **kwargs: Any) -> Any: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def number(request) -> str:
    return str(request.param)

@pytest.fixture
def n(request) -> bytes:
    return b""
```

`test_indirect.py`:

```py
import pytest

def indirect() -> bool:
    return True

@pytest.mark.parametrize("number", [1], indirect=True)  # error: [dynamic-function-decorator-return]
def test_all(number) -> None:
    reveal_type(number)  # revealed: str

@pytest.mark.parametrize("number, other", [(1, 2)], indirect=["number"])  # error: [dynamic-function-decorator-return]
def test_some(number, other) -> None:
    reveal_type(number)  # revealed: str
    reveal_type(other)  # revealed: other@test_some

@pytest.mark.parametrize("n, number", [(1, 2)], indirect="n")  # error: [dynamic-function-decorator-return]
def test_string(n, number) -> None:
    reveal_type(n)  # revealed: bytes
    reveal_type(number)  # revealed: number@test_string

@pytest.mark.parametrize("number", [1], indirect=False)  # error: [dynamic-function-decorator-return]
def test_none(number) -> None:
    reveal_type(number)  # revealed: number@test_none

@pytest.mark.parametrize("number", [1], indirect=indirect())  # error: [dynamic-function-decorator-return]
def test_unknown(number) -> None:
    reveal_type(number)  # revealed: number@test_unknown

@pytest.mark.parametrize("number", [1], indirect=True)  # error: [dynamic-function-decorator-return]
# error: [invalid-fixture-type] "Fixture `number` provides `str`, but the parameter is annotated `int`"
def test_annotated(number: int) -> None: ...
@pytest.mark.parametrize("missing", [1], indirect=True)  # error: [dynamic-function-decorator-return]
def test_missing(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

## A parametrized name is one the test uses

pytest checks each name a `parametrize` mark passes against the names the test uses: those it asks
the fixtures for, those its `usefixtures` marks and the autouse fixtures that serve it give, and
those each of their fixtures asks for in turn. A name none of them uses fails the test's collection.

### Names the test asks for

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/mark/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/mark/structures.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., autouse: bool = False, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(
    function: None = ..., *, scope: str = ..., autouse: bool = False, name: str | None = None
) -> FixtureFunctionMarker: ...
```

`test_own.py`:

```py
import pytest

@pytest.mark.parametrize("a", [1])
def test_asks(a) -> None: ...
@pytest.mark.parametrize("nowhere", [1])  # error: [invalid-parametrize] "`test_unused` uses no argument `nowhere` to parametrize"
def test_unused() -> None: ...
@pytest.mark.parametrize("missing", [1], indirect=True)  # error: [invalid-parametrize] "uses no fixture `missing`"
def test_indirect() -> None: ...

# error: [invalid-parametrize] "`test_default` already takes an argument `default` with a default value"
@pytest.mark.parametrize("default", [1])
def test_default(default=0) -> None: ...
```

pytest asks the fixtures for no positional-only parameter, and for no receiver:

`test_receivers.py`:

```py
import pytest

@pytest.mark.parametrize("only", [1])  # error: [invalid-parametrize] "uses no argument `only`"
def test_positional_only(only, /) -> None: ...

class TestMethod:
    @pytest.mark.parametrize("self", [1])  # error: [invalid-parametrize] "`test_receiver` uses no argument `self` to parametrize"
    def test_receiver(self) -> None: ...
```

### Names the fixtures the test uses ask for

pytest looks each name up from the test, and a fixture that asks for its own name asks for the
fixture it overrides. It does not look up a name a `parametrize` mark passes directly, so what a
fixture of that name asks for is not used.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/mark/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/mark/structures.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., autouse: bool = False, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(
    function: None = ..., *, scope: str = ..., autouse: bool = False, name: str | None = None
) -> FixtureFunctionMarker: ...
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def uses_dependency(dependency) -> None: ...
@pytest.fixture
def overridden(base_dependency) -> None: ...
```

`test_closure.py`:

```py
import pytest

@pytest.mark.parametrize("dependency", [1])
def test_dependency(uses_dependency) -> None: ...
@pytest.fixture
def overridden(overridden) -> None: ...
@pytest.mark.parametrize("base_dependency", [1])
def test_override(overridden) -> None: ...
@pytest.fixture
def shadowed(shadowed_dependency) -> None: ...
@pytest.mark.parametrize("shadowed", [1])
@pytest.mark.parametrize("shadowed_dependency", [2])  # error: [invalid-parametrize] "uses no argument `shadowed_dependency`"
def test_shadowed(shadowed) -> None: ...
```

### Names autouse fixtures and `usefixtures` marks give

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/mark/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/mark/structures.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., autouse: bool = False, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(
    function: None = ..., *, scope: str = ..., autouse: bool = False, name: str | None = None
) -> FixtureFunctionMarker: ...
```

`conftest.py`:

```py
import pytest

@pytest.fixture(autouse=True)
def automatic(automatic_dependency) -> None: ...
@pytest.fixture
def used(used_dependency) -> None: ...
```

`test_autouse.py`:

```py
import pytest

@pytest.mark.parametrize("automatic_dependency", [1])
def test_autouse() -> None: ...

class TestClass:
    @pytest.fixture(autouse=True)
    def per_class(self, class_dependency) -> None: ...
    @pytest.mark.parametrize("class_dependency", [1])
    def test_autouse_method(self) -> None: ...

@pytest.mark.parametrize("class_dependency", [1])  # error: [invalid-parametrize] "uses no argument `class_dependency`"
def test_outside_the_class() -> None: ...
@pytest.mark.usefixtures("used")
@pytest.mark.parametrize("used_dependency", [1])
def test_used() -> None: ...
```

`test_pytestmark.py`:

```py
import pytest

pytestmark = pytest.mark.usefixtures("used")

@pytest.mark.parametrize("used_dependency", [1])
def test_used_by_the_module() -> None: ...
```

pytest checks the marks of a test against the names it computes under each node it collects the test
under, so a name the autouse fixtures or `usefixtures` marks of any of them give is not reported:

`test_collected_twice.py`:

```py
import pytest

@pytest.mark.parametrize("dependency_elsewhere", [1])
def test_collected_twice() -> None: ...
```

`test_collecting.py`:

```py
import pytest

from test_collected_twice import test_collected_twice

@pytest.fixture(autouse=True)
def automatic_here(dependency_elsewhere) -> None: ...
```

A fixture a `conftest.py` binds through `globals()`, made by one of its functions, is autouse only
when that function's declaration says so:

`written/conftest.py`:

```py
import pytest

def make(scope: str):
    @pytest.fixture(scope=scope, name=f"_{scope}_runner")
    def runner() -> None: ...

    return runner

globals()["_function_runner"] = make("function")
```

`written/test_written.py`:

```py
import pytest

@pytest.mark.parametrize("unused", [1])  # error: [invalid-parametrize] "uses no argument `unused`"
def test_written() -> None: ...
```

### Names the configuration's `usefixtures` gives

The `usefixtures` option of the configuration has every test use the fixtures it names, as autouse
fixtures of the whole session do:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/mark/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/mark/structures.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., autouse: bool = False, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(
    function: None = ..., *, scope: str = ..., autouse: bool = False, name: str | None = None
) -> FixtureFunctionMarker: ...
```

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
usefixtures = "configured"
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def configured(configured_dependency) -> None: ...
```

`test_configured.py`:

```py
import pytest

@pytest.mark.parametrize("configured_dependency", [1])
def test_configured() -> None: ...
@pytest.mark.parametrize("other", [1])  # error: [invalid-parametrize] "uses no argument `other`"
def test_other() -> None: ...
```

### Names a `pytest_generate_tests` hook adds

A hook runs before pytest applies the marks, so a name it adds to `metafunc.fixturenames` may be
parametrized, while what its fixture asks for is not added.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/mark/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/mark/structures.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition:
    __name__: str

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., autouse: bool = False, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(
    function: None = ..., *, scope: str = ..., autouse: bool = False, name: str | None = None
) -> FixtureFunctionMarker: ...
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def _factory(factory_dependency) -> None: ...
def pytest_generate_tests(metafunc):
    if "listed" not in metafunc.fixturenames:
        metafunc.fixturenames.append("appended")
    metafunc.fixturenames.append(_factory.__name__)
```

`test_hook.py`:

```py
import pytest

@pytest.mark.parametrize("appended", [1])
def test_appended() -> None: ...
@pytest.mark.parametrize("_factory", [1])
def test_appended_by_name() -> None: ...
@pytest.mark.parametrize("factory_dependency", [1])  # error: [invalid-parametrize] "uses no argument `factory_dependency`"
def test_not_appended() -> None: ...
```

### Names that cannot be bounded are not reported

A name stays unreported when the test may use names the checker does not read: through a binding
that may hold an autouse fixture, a hook that adds a name it does not spell, a
`pytest_pycollect_makeitem` hook, or a decorator that may give the test marks.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/mark/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/mark/structures.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., autouse: bool = False, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(
    function: None = ..., *, scope: str = ..., autouse: bool = False, name: str | None = None
) -> FixtureFunctionMarker: ...
```

`unread/conftest.py`:

```py
from helpers import make_fixture  # error: [import-not-found]

automatic = make_fixture()
```

`unread/test_unread.py`:

```py
import pytest

@pytest.mark.parametrize("anything", [1])
def test_unread() -> None: ...
```

`hooked/conftest.py`:

```py
def pytest_generate_tests(metafunc):
    metafunc.fixturenames.append(compute())

def compute() -> str:
    return "computed"
```

`hooked/test_hooked.py`:

```py
import pytest

@pytest.mark.parametrize("computed", [1])
def test_hooked() -> None: ...
```

`collecting/conftest.py`:

```py
def pytest_pycollect_makeitem(collector, name, obj):
    return None
```

`collecting/test_collecting.py`:

```py
import pytest

@pytest.mark.parametrize("given", [1])
def test_collecting() -> None: ...
```

`test_decorated.py`:

```py
import pytest
from typing import Callable, TypeVar

F = TypeVar("F", bound=Callable[..., object])

def marking(function: F) -> F:
    return pytest.mark.usefixtures("marked")(function)

@pytest.mark.parametrize("marked", [1])
@marking
def test_decorated() -> None: ...
```

### Names a plugin's `pytest_pycollect_makeitem` hook gives

A plugin's `pytest_pycollect_makeitem` hook runs before pytest makes the test's item, and may give
the test marks. anyio's gives a coroutine test a `usefixtures("anyio_backend")` mark, in its auto
mode or when the test has an `anyio` mark, while any other plugin's hook may give a test any name.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/mark/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/mark/structures.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., autouse: bool = False, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(
    function: None = ..., *, scope: str = ..., autouse: bool = False, name: str | None = None
) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/anyio/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/anyio/pytest_plugin.py`:

```py
def pytest_pycollect_makeitem(collector, name, obj):
    return None
```

`/.venv/<path-to-site-packages>/anyio-4.16.0.dist-info/entry_points.txt`:

```text
[pytest11]
anyio = anyio.pytest_plugin
```

`test_anyio.py`:

```py
import pytest

@pytest.mark.anyio
@pytest.mark.parametrize("anyio_backend", ["asyncio"])
async def test_coroutine() -> None: ...
@pytest.mark.parametrize("anyio_backend", ["asyncio"])  # error: [invalid-parametrize] "uses no argument `anyio_backend`"
def test_function() -> None: ...
```

## Fixtures from installed plugins

A distribution provides a pytest plugin through an entry point in the `pytest11` group of its
metadata, and pytest registers each one when a session starts. A plugin's fixtures resolve after the
module's and the `conftest.py` chain's, and take the types their declarations give them.

### A plugin's fixtures resolve and take its types

The entry point names the plugin module, which here imports its fixtures from another module, as
pytest-django's does.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_widgets/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/pytest_widgets/fixtures.py`:

```py
import pytest

class Widget: ...

@pytest.fixture
def widget() -> Widget:
    return Widget()
```

`/.venv/<path-to-site-packages>/pytest_widgets/plugin.py`:

```py
from pytest_widgets.fixtures import widget
```

`/.venv/<path-to-site-packages>/pytest_widgets-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
widgets = pytest_widgets.plugin
```

`test_widgets.py`:

```py
from pytest_widgets.fixtures import Widget

def test_unannotated(widget) -> None:
    reveal_type(widget)  # revealed: Widget

def test_annotated(widget: Widget) -> None:  # no diagnostic
    ...

# error: [invalid-fixture-type] "Fixture `widget` provides `Widget`, but the parameter is annotated `int`"
def test_mismatch(widget: int) -> None: ...
```

### A fixture declared by calling the decorator

pytest-mock declares its fixtures by calling `pytest.fixture` on a function rather than decorating
one. The binding's name is the fixture's name, unless the call gives another.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_mocking/__init__.py`:

```py
from typing import Iterator
import pytest

class Mocker: ...

def _mocker() -> Iterator[Mocker]:
    yield Mocker()

mocker = pytest.fixture()(_mocker)
class_mocker = pytest.fixture(scope="class")(_mocker)
renamed = pytest.fixture(_mocker, name="other_mocker")
```

`/.venv/<path-to-site-packages>/pytest_mocking-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
pytest_mocking = pytest_mocking
```

`test_mocking.py`:

```py
def test_it(mocker, class_mocker, other_mocker) -> None:
    reveal_type(mocker)  # revealed: Mocker
    reveal_type(class_mocker)  # revealed: Mocker
    reveal_type(other_mocker)  # revealed: Mocker

def test_renamed(renamed) -> None:  # error: [unknown-fixture] "No fixture named `renamed` is defined"
    ...
```

### A name no plugin provides is reported

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_widgets/__init__.py`:

```py
import pytest

class Widget: ...

@pytest.fixture
def widget() -> Widget:
    return Widget()
```

`/.venv/<path-to-site-packages>/pytest_widgets-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
widgets = pytest_widgets
```

`test_widgets.py`:

```py
def test_it(widget, gadget) -> None:  # error: [unknown-fixture] "No fixture named `gadget` is defined"
    ...
```

### A project fixture shadows a plugin's

A fixture in the module or a `conftest.py` is found before any plugin's.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_widgets/__init__.py`:

```py
import pytest

class Widget: ...

@pytest.fixture
def widget() -> Widget:
    return Widget()
```

`/.venv/<path-to-site-packages>/pytest_widgets-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
widgets = pytest_widgets
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def widget() -> str:
    return "from the conftest"
```

`test_widgets.py`:

```py
def test_it(widget) -> None:
    reveal_type(widget)  # revealed: str
```

### `-p no:` disables a plugin

pytest reads `addopts` from the first configuration file it finds walking up from a test module, and
a `-p no:<name>` there blocks the plugin registered under that name — an entry point's name.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_widgets/__init__.py`:

```py
import pytest

class Widget: ...

@pytest.fixture
def widget() -> Widget:
    return Widget()
```

`/.venv/<path-to-site-packages>/pytest_widgets-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
widgets = pytest_widgets
```

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
addopts = "-p no:widgets"
```

`test_widgets.py`:

```py
def test_it(widget) -> None:  # error: [unknown-fixture] "No fixture named `widget` is defined"
    ...
```

### `-p no:` in `addopts` keeps a core plugin's fixtures

pytest registers its own plugins before it reads `addopts`. Blocking one afterwards unregisters it,
but its fixtures stay.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ("tmpdir",)
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/tmpdir.py`:

```py
import pytest

@pytest.fixture
def tmp_path() -> bytes:
    return b""
```

`pytest.ini`:

```text
[pytest]
addopts = -p no:tmpdir
```

`test_tmp.py`:

```py
def test_it(tmp_path) -> None:
    reveal_type(tmp_path)  # revealed: bytes
```

### A configuration further out may load a blocked plugin

pytest uses the configuration nearest to what it is asked to run. Running the outer directory here
loads the plugin that running the inner one blocks, so its fixtures are neither reported nor typed.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_widgets/__init__.py`:

```py
import pytest

class Widget: ...

@pytest.fixture
def widget() -> Widget:
    return Widget()
```

`/.venv/<path-to-site-packages>/pytest_widgets-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
widgets = pytest_widgets
```

`pytest.ini`:

```text
[pytest]
```

`inner/pytest.ini`:

```text
[pytest]
addopts = -p no:widgets
```

`inner/test_widgets.py`:

```py
def test_it(widget) -> None:  # no diagnostic
    reveal_type(widget)  # revealed: widget@test_it

def test_unknown(gadget) -> None:  # error: [unknown-fixture] "No fixture named `gadget` is defined"
    ...
```

### Native toml configuration depends on pytest's version

pytest reads `[tool.pytest]` and `pytest.toml` since 9.0 and looks past them before, so a plugin
blocked there is not known to be.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_widgets/__init__.py`:

```py
import pytest

class Widget: ...

@pytest.fixture
def widget() -> Widget:
    return Widget()
```

`/.venv/<path-to-site-packages>/pytest_widgets-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
widgets = pytest_widgets
```

`pytest.toml`:

```toml
[pytest]
addopts = ["-p", "no:widgets"]
```

`test_widgets.py`:

```py
def test_it(widget) -> None:  # no diagnostic
    ...
```

### `--disable-plugin-autoload` loads only the plugins `-p` names

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_widgets/__init__.py`:

```py
import pytest

class Widget: ...

@pytest.fixture
def widget() -> Widget:
    return Widget()
```

`/.venv/<path-to-site-packages>/pytest_widgets-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
widgets = pytest_widgets
```

`/.venv/<path-to-site-packages>/pytest_gadgets/__init__.py`:

```py
import pytest

@pytest.fixture
def gadget() -> int:
    return 1
```

`/.venv/<path-to-site-packages>/pytest_gadgets-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
gadgets = pytest_gadgets
```

`pytest.ini`:

```text
[pytest]
addopts =
    --disable-plugin-autoload
    -p widgets
```

`test_widgets.py`:

```py
from pytest_widgets import Widget

def test_it(widget, gadget) -> None:  # error: [unknown-fixture] "No fixture named `gadget` is defined"
    reveal_type(widget)  # revealed: Widget
```

### `pytest_plugins` in a `conftest.py`

A `conftest.py` names further plugins in `pytest_plugins`: modules, or the names of entry points.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`fixtures/shared.py`:

```py
import pytest

@pytest.fixture
def shared() -> bytes:
    return b""
```

`conftest.py`:

```py
pytest_plugins = ["fixtures.shared"]
```

`tests/test_shared.py`:

```py
def test_it(shared) -> None:
    reveal_type(shared)  # revealed: bytes
```

### Plugins registered in an unknown order are equally viable

pytest loads the entry points in the order the filesystem lists the installed distributions, which
nothing records. When two plugins provide a fixture of the same name, either may be the one pytest
uses, so the parameter receives the type of either.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_first/__init__.py`:

```py
import pytest

@pytest.fixture
def resource() -> int:
    return 1
```

`/.venv/<path-to-site-packages>/pytest_first-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
first = pytest_first
```

`/.venv/<path-to-site-packages>/pytest_second/__init__.py`:

```py
import pytest

@pytest.fixture
def resource() -> str:
    return ""
```

`/.venv/<path-to-site-packages>/pytest_second-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
second = pytest_second
```

`test_resource.py`:

```py
def test_it(resource) -> None:
    reveal_type(resource)  # revealed: int | str
```

### A plugin that cannot be read leaves unknown names unreported

An entry point whose module the checker cannot resolve may provide any fixture, so a name no
readable plugin provides is neither reported nor typed.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_widgets/__init__.py`:

```py
import pytest

class Widget: ...

@pytest.fixture
def widget() -> Widget:
    return Widget()
```

`/.venv/<path-to-site-packages>/pytest_widgets-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
widgets = pytest_widgets
```

`/.venv/<path-to-site-packages>/pytest_compiled-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
compiled = pytest_compiled
```

`test_widgets.py`:

```py
from pytest_widgets import Widget

def test_it(widget, anything) -> None:  # no diagnostic
    reveal_type(widget)  # revealed: Widget
    reveal_type(anything)  # revealed: anything@test_it
```

### `pytest_plugins` that is not static leaves unknown names unreported

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`conftest.py`:

```py
def plugins() -> list[str]:
    return []

pytest_plugins = plugins()
```

`test_it.py`:

```py
def test_it(anything) -> None:  # no diagnostic
    ...
```

### A `pytest_generate_tests` hook supplies the names it parametrizes

`metafunc.parametrize` gives a test an argument without a fixture for each name it parametrizes
directly, so a plugin's hook leaves those names unreported, and only those.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import hookimpl as hookimpl
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Any

class HookimplMarker:
    def __init__(self, project_name: str) -> None: ...
    def __call__(self, function: Any = None, *, tryfirst: bool = False) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from pluggy import HookimplMarker

hookimpl = HookimplMarker("pytest")

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_generating.py`:

```py
import pytest

@pytest.hookimpl(tryfirst=True)
def pytest_generate_tests(metafunc):
    if "widget" in metafunc.fixturenames:
        metafunc.parametrize("widget", ["a"])
```

`/.venv/<path-to-site-packages>/pytest_generating-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
generating = pytest_generating
```

`test_it.py`:

```py
def test_widget(widget) -> None:  # no diagnostic
    ...

# error: [unknown-fixture] "No fixture named `gadget` is defined"
def test_gadget(gadget) -> None: ...
```

A name it parametrizes indirectly is still looked up among the fixtures:

`indirect/conftest.py`:

```py
def pytest_generate_tests(metafunc):
    metafunc.parametrize("gadget", ["a"], indirect=True)
```

`indirect/test_indirect.py`:

```py
# error: [unknown-fixture] "No fixture named `gadget` is defined"
def test_it(gadget) -> None: ...
```

A hook that passes `metafunc` on may parametrize any name:

`opaque/conftest.py`:

```py
pytest_plugins = ["pytest_opaque"]
```

`/.venv/<path-to-site-packages>/pytest_opaque.py`:

```py
def parametrize(metafunc) -> None:
    metafunc.parametrize("gadget", ["a"])

def pytest_generate_tests(metafunc):
    parametrize(metafunc)
```

`opaque/test_opaque.py`:

```py
def test_it(gadget) -> None:  # no diagnostic
    ...
```

A hook may read the test's item and the configuration off `metafunc`, and pass them on. Through
private api either can add fixtures, but so can the item and the configuration every other hook
receives, and neither is taken to add any:

`items/conftest.py`:

```py
def selected(config, definition) -> bool:
    return True

def pytest_generate_tests(metafunc):
    if metafunc.definition.nodeid and selected(metafunc.config, metafunc.definition):
        metafunc.parametrize("sprocket", ["a"])
```

`items/test_items.py`:

```py
def test_sprocket(sprocket) -> None:  # no diagnostic
    ...

# error: [unknown-fixture] "No fixture named `gadget` is defined"
def test_gadget(gadget) -> None: ...
```

### A plugin's binding that may hold a fixture leaves its name unreported

pytest takes any attribute holding a fixture object as a fixture, however it was made.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_making.py`:

```py
import logging
from missing import imported

logger = logging.getLogger(__name__)
```

`/.venv/<path-to-site-packages>/pytest_making-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
making = pytest_making
```

`test_it.py`:

```py
# error: [unknown-fixture] "No fixture named `gadget` is defined"
def test_it(imported, gadget) -> None: ...
```

A fixture whose name is computed, or that something other than pytest's decorator makes, may have
any name:

`computed/conftest.py`:

```py
pytest_plugins = ["pytest_naming"]
```

`/.venv/<path-to-site-packages>/pytest_naming.py`:

```py
import pytest

def name() -> str:
    return "gadget"

@pytest.fixture(name=name())
def implementation() -> int:
    return 1
```

`computed/test_named.py`:

```py
def test_it(gadget) -> None:  # no diagnostic
    ...
```

A name an f-string spells may only be one its literal text matches:

`patterned/conftest.py`:

```py
pytest_plugins = ["pytest_patterned"]
```

`/.venv/<path-to-site-packages>/pytest_patterned.py`:

```py
import pytest

def scope() -> str:
    return "function"

@pytest.fixture(name=f"_{scope()}_scoped_runner")
def runner() -> int:
    return 1
```

`patterned/test_patterned.py`:

```py
def test_it(_function_scoped_runner) -> None:  # no diagnostic
    ...

# error: [unknown-fixture] "No fixture named `_function_scoped_runer` is defined"
def test_misspelled(_function_scoped_runer) -> None: ...

# error: [unknown-fixture] "No fixture named `runner` is defined"
def test_binding(runner) -> None: ...
```

`made/conftest.py`:

```py
pytest_plugins = ["pytest_factory"]
```

`/.venv/<path-to-site-packages>/pytest_factory.py`:

```py
from missing import make

resource = make("gadget")
```

`made/test_made.py`:

```py
def test_it(gadget) -> None:  # no diagnostic
    ...
```

A fixture declared in a function of a plugin may be made an attribute of it, such as through
`globals()`, under the name its decorator gives it:

`declared/conftest.py`:

```py
pytest_plugins = ["pytest_declaring"]
```

`/.venv/<path-to-site-packages>/pytest_declaring.py`:

```py
import pytest

def make_literal():
    @pytest.fixture(name="widget")
    def literal() -> int:
        return 1

    return literal

def make_runner(scope: str):
    @pytest.fixture(name=f"_{scope}_scoped_runner")
    def runner() -> int:
        return 1

    return runner

globals()["widget"] = make_literal()
for scope in ("function", "session"):
    globals()[f"_{scope}_scoped_runner"] = make_runner(scope)
```

`declared/test_declared.py`:

```py
def test_literal(widget) -> None:  # no diagnostic
    ...
def test_runner(_session_scoped_runner) -> None:  # no diagnostic
    ...

# error: [unknown-fixture] "No fixture named `_session_scoped_runer` is defined"
def test_misspelled(_session_scoped_runer) -> None: ...

# error: [unknown-fixture] "No fixture named `literal` is defined"
def test_binding(literal) -> None: ...
```

One its decorator gives no name, or a name that is not literal text, may have any name:

`undeclared/conftest.py`:

```py
pytest_plugins = ["pytest_undeclaring"]
```

`/.venv/<path-to-site-packages>/pytest_undeclaring.py`:

```py
import pytest

def make():
    @pytest.fixture
    def inner() -> int:
        return 1

    return inner
```

`undeclared/test_undeclared.py`:

```py
def test_it(gadget) -> None:  # no diagnostic
    ...
```

### From pytest 8.4 only a fixture object is a fixture

From pytest 8.4, an attribute is a fixture only when its value is exactly a
`FixtureFunctionDefinition`, which only `pytest.fixture` makes. A binding whose type rules that out
holds no fixture, whatever kind of value it is: a type alias, a class, a number, or what a function
annotated to return something else returns. One whose type does not rule it out may still hold one.
The installed version is read off `_pytest._version`:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/pytest_typed.py`:

```py
from pathlib import Path
from typing import Literal

from missing import unknown
from pytest_typed_helpers import count

ScopeName = Literal["session", "function"]
PathAlias = Path
LIMIT = 60 * 60
counted = count()
```

`/.venv/<path-to-site-packages>/pytest_typed_helpers.py`:

```py
from typing import Any

def count() -> int:
    return 1

def make() -> Any:
    return 1
```

`/.venv/<path-to-site-packages>/pytest_typed-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
typed = pytest_typed
```

`test_typed.py`:

```py
# error: [unknown-fixture] "No fixture named `ScopeName` is defined"
def test_type_alias(ScopeName) -> None: ...

# error: [unknown-fixture] "No fixture named `PathAlias` is defined"
def test_class(PathAlias) -> None: ...

# error: [unknown-fixture] "No fixture named `LIMIT` is defined"
def test_computed(LIMIT) -> None: ...

# error: [unknown-fixture] "No fixture named `counted` is defined"
def test_returned(counted) -> None: ...
def test_unknown(unknown) -> None:  # no diagnostic
    ...
```

A test module or `conftest.py` is read the same way:

`local/conftest.py`:

```py
from pytest_typed import ScopeName as imported_alias
from pytest_typed_helpers import count

counted_here = count()
```

`local/test_local.py`:

```py
# error: [unknown-fixture] "No fixture named `counted_here` is defined"
def test_returned(counted_here) -> None: ...

# error: [unknown-fixture] "No fixture named `imported_alias` is defined"
def test_imported(imported_alias) -> None: ...
```

So a call typed `Any` may give back a fixture there too, which may carry a name of its own, so every
name it does not find is left unreported, as in a plugin. A fixture it does find keeps its type:

`gradual/conftest.py`:

```py
import pytest
from pytest_typed_helpers import make

made_here = make()

@pytest.fixture
def known() -> int:
    return 1
```

`gradual/test_gradual.py`:

```py
from typing import reveal_type

def test_any(made_here, anything_else) -> None:  # no diagnostic
    ...
def test_known(known) -> None:
    reveal_type(known)  # revealed: int
```

### A decorator's declared type is taken as proof

With pytest 8.4 or later, what a decorator gives back is read off its declared type alone, even
where its body says otherwise. A wrapper that declares it gives back the function it is given makes
no fixture as far as the checker can tell, though at runtime it gives back the fixture
`pytest.fixture` made, so a request of it is reported:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`mylib.py`:

```py
from typing import Callable, TypeVar, cast
import pytest

F = TypeVar("F", bound=Callable[..., object])

def session_fixture(function: F) -> F:
    return cast(F, pytest.fixture(scope="session")(function))
```

`wrapper/conftest.py`:

```py
from mylib import session_fixture

@session_fixture
def database() -> int:
    return 1
```

`wrapper/test_wrapper.py`:

```py
def test_it(database) -> None:  # error: [unknown-fixture] "No fixture named `database` is defined"
    ...
```

An honest decorator of the same type on a helper says the same, which is what pytest finds: no
fixture of that name.

`helper/conftest.py`:

```py
import functools
from typing import Callable, TypeVar

F = TypeVar("F", bound=Callable[..., object])

def logged(function: F) -> F:
    @functools.wraps(function)
    def wrapper(*args: object, **kwargs: object) -> object:
        return function(*args, **kwargs)

    return wrapper  # type: ignore

@logged
def make_user() -> dict[str, str]:
    return {"name": "a"}
```

`helper/test_helper.py`:

```py
def test_it(make_user) -> None:  # error: [unknown-fixture] "No fixture named `make_user` is defined"
    ...
```

So a plugin's decorated helper does not leave a misspelled request unreported either:

`/.venv/<path-to-site-packages>/pytest_helpers.py`:

```py
import functools
from typing import Callable, TypeVar

import pytest

F = TypeVar("F", bound=Callable[..., object])

def retry(function: F) -> F:
    @functools.wraps(function)
    def wrapper(*args: object, **kwargs: object) -> object:
        return function(*args, **kwargs)

    return wrapper  # type: ignore

@pytest.fixture
def remote() -> bytes:
    return b""

@retry
def fetch_remote() -> bytes:
    return b""
```

`/.venv/<path-to-site-packages>/pytest_helpers-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
helpers = pytest_helpers
```

`plugin/test_plugin.py`:

```py
def test_it(remote) -> None: ...
def test_misspelled(remot) -> None:  # error: [unknown-fixture] "No fixture named `remot` is defined"
    ...
```

### A binding of a fixture that requests it

A binding that holds a fixture object may be a fixture of its own name, even when the fixture it
holds requests it, which pytest reports at runtime as a recursive dependency. Its type depends on
the fixture's, which depends on the fixture's body, where the request is looked up. The test module
comes first, so that it is checked first and asks for the binding from inside that body:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`test_recursive.py`:

```py
def test_alias(alias, requests_alias) -> None:  # no diagnostic
    ...
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def requests_alias(alias):
    return alias

alias = requests_alias
```

### Before pytest 8.4 any value may be a fixture

Earlier versions take any object whose `_pytestfixturefunction` attribute holds a fixture marker,
and most objects can be given an attribute at runtime, so a binding's type rules nothing out:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (8, 3, 5)
```

`/.venv/<path-to-site-packages>/pytest_typed.py`:

```py
from pathlib import Path
from typing import Literal

from missing import unknown
from pytest_typed_helpers import count

ScopeName = Literal["session", "function"]
PathAlias = Path
LIMIT = 60 * 60
counted = count()
```

`/.venv/<path-to-site-packages>/pytest_typed_helpers.py`:

```py
from typing import Any

def count() -> int:
    return 1

def make() -> Any:
    return 1
```

`/.venv/<path-to-site-packages>/pytest_typed-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
typed = pytest_typed
```

`test_typed.py`:

```py
def test_type_alias(ScopeName) -> None:  # no diagnostic
    ...
def test_returned(counted) -> None:  # no diagnostic
    ...
```

### A pre-release of pytest 8.4.0 is read as an earlier version

A pre-release of 8.4.0 may predate the change, so a binding's type rules nothing out there either:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (8, 4, 0, "rc1")
```

`/.venv/<path-to-site-packages>/pytest_typed.py`:

```py
def count() -> int:
    return 1

counted = count()
```

`/.venv/<path-to-site-packages>/pytest_typed-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
typed = pytest_typed
```

`test_typed.py`:

```py
def test_returned(counted) -> None:  # no diagnostic
    ...
```

### A later plugin's binding that may be a fixture shadows an earlier plugin's fixture

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ("tmpdir",)
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/tmpdir.py`:

```py
import pytest

@pytest.fixture
def tmp_path() -> bytes:
    return b""
```

`/.venv/<path-to-site-packages>/pytest_shadowing.py`:

```py
from missing import make

tmp_path = make()
```

`/.venv/<path-to-site-packages>/pytest_shadowing-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
shadowing = pytest_shadowing
```

`test_it.py`:

```py
def test_it(tmp_path: str) -> None:  # no diagnostic
    ...
```

### An unannotated plugin fixture is gradual

A plugin's fixture takes the type its declaration gives it. One that declares none resolves, and is
left gradual: nothing is recovered from the body of a plugin's function.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_weaving.py`:

```py
import pytest

class Thread:
    weave: int

@pytest.fixture
def thread(first):
    return Thread()

@pytest.fixture
def weave(thread):
    return thread.weave

@pytest.fixture
def first(second):
    return second

@pytest.fixture
def second(first, weave):
    return first
```

`/.venv/<path-to-site-packages>/pytest_weaving-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
weaving = pytest_weaving
```

`test_weaving.py`:

```py
def test_it(thread, weave) -> None:
    reveal_type(thread)  # revealed: thread@test_it
    reveal_type(weave)  # revealed: weave@test_it

def test_cycle(first, second) -> None:  # no diagnostic
    ...
```

### What a plugin's fixture provides

A fixture that yields provides what it yields, and one that returns an iterator provides the
iterator. A decorator below the fixture's decides what the fixture returns, so the annotation no
longer says.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_providing.py`:

```py
from contextlib import contextmanager
from typing import Iterator
import pytest

@pytest.fixture
def yielded() -> Iterator[int]:
    yield 1

@pytest.fixture
def returned() -> Iterator[int]:
    return iter([1, 2])

@pytest.fixture
@contextmanager
def decorated() -> Iterator[int]:
    yield 1
```

`/.venv/<path-to-site-packages>/pytest_providing-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
providing = pytest_providing
```

`test_it.py`:

```py
def test_it(yielded, returned, decorated) -> None:
    reveal_type(yielded)  # revealed: int
    reveal_type(returned)  # revealed: Iterator[int]
    reveal_type(decorated)  # revealed: decorated@test_it
```

### A plugin's fixture is not used where something nearer may supply the argument

A module or `conftest.py` that binds the name otherwise than by a decorated function, such as by
importing a fixture, shadows a plugin's fixture of that name.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_widgets/__init__.py`:

```py
import pytest

class Widget: ...

@pytest.fixture
def widget() -> Widget:
    return Widget()
```

`/.venv/<path-to-site-packages>/pytest_widgets-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
widgets = pytest_widgets
```

`helpers.py`:

```py
import pytest

@pytest.fixture
def widget() -> str:
    return ""
```

`imported/conftest.py`:

```py
from helpers import widget
```

`imported/test_imported.py`:

```py
def test_it(widget: str) -> None:  # no diagnostic
    ...
```

`test_assigned.py`:

```py
import pytest

def _widget() -> str:
    return ""

widget = pytest.fixture(_widget)

def test_it(widget: str) -> None:  # no diagnostic
    ...
```

A `mock.patch` decorator passes the test the mock it makes, ahead of the arguments pytest passes.

`test_decorated.py`:

```py
from unittest import mock

@mock.patch("os.getcwd")
def test_it(widget: mock.MagicMock) -> None:  # no diagnostic
    ...
```

A `pytestmark` may parametrize every test of its module, and a `pytest_generate_tests` hook may
parametrize any of them.

`test_marked.py`:

```py
import pytest
from missing import marks  # error: [import-not-found]

pytestmark = marks

def test_it(widget: str) -> None:  # no diagnostic
    ...
```

`test_generated.py`:

```py
def pytest_generate_tests(metafunc):
    metafunc.parametrize("widget", ["a"])

def test_it(widget: str) -> None:  # no diagnostic
    ...
```

### A fixture that overrides a plugin's receives the one it overrides

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_widgets/__init__.py`:

```py
import pytest

class Widget: ...

@pytest.fixture
def widget() -> Widget:
    return Widget()
```

`/.venv/<path-to-site-packages>/pytest_widgets-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
widgets = pytest_widgets
```

`test_override.py`:

```py
import pytest
from pytest_widgets import Widget

@pytest.fixture
def widget(widget: Widget) -> int:  # no diagnostic
    reveal_type(widget)  # revealed: Widget
    return 1

def test_it(widget) -> None:
    reveal_type(widget)  # revealed: int
```

### A configuration below the project's root

Running the project's root does not find the configuration of a directory below it.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_widgets/__init__.py`:

```py
import pytest

class Widget: ...

@pytest.fixture
def widget() -> Widget:
    return Widget()
```

`/.venv/<path-to-site-packages>/pytest_widgets-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
widgets = pytest_widgets
```

`tests/pytest.ini`:

```text
[pytest]
addopts = -p no:widgets
```

`tests/test_widgets.py`:

```py
def test_it(widget) -> None:  # no diagnostic
    ...
```

### A `conftest.py` above the configuration's directory

pytest loads no `conftest.py` above the directory of its configuration file, from wherever it is
run:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/conftest.py`:

```py
import pytest

@pytest.fixture
def above() -> int:
    return 1
```

`pytest.ini`:

```text
[pytest]
```

`test_bounded.py`:

```py
def test_it(above) -> None:  # error: [unknown-fixture] "No fixture named `above` is defined"
    ...
```

### A `conftest.py` above a `pyproject.toml` that configures nothing

Without a configuration file, pytest 8.1 and later take the nearest `pyproject.toml` for one, so
they do not load a `conftest.py` above it either, while an earlier pytest loads it when run from
above. The fixture is neither reported nor taken for the parameter's type:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`/conftest.py`:

```py
import pytest

@pytest.fixture
def above() -> int:
    return 1
```

`pyproject.toml`:

```toml
[project]
name = "bounded"
version = "0"
```

`test_bounded.py`:

```py
def test_it(above) -> None:  # ok
    reveal_type(above)  # revealed: above@test_it
```

### `pytest_plugins` changed after it is assigned

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`conftest.py`:

```py
pytest_plugins = []
pytest_plugins.append("fixtures")
```

`test_it.py`:

```py
def test_it(anything) -> None:  # no diagnostic
    ...
```

### A `conftest.py` of a sibling test directory

Running the project's root loads `tests/conftest.py` before `src`'s tests are collected, so the
plugins it names may serve them.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`tests/conftest.py`:

```py
pytest_plugins = ["fixtures"]
```

`src/test_it.py`:

```py
def test_it(anything) -> None:  # no diagnostic
    ...
```

## Ordinary functions are untouched

A function pytest does not manage keeps the ordinary rules for an unannotated parameter, even when a
fixture of that name is in scope.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_ordinary.py`:

```py
import pytest

@pytest.fixture
def number() -> int:
    return 1

# a helper, not a test: pytest never calls it, so `number` is an ordinary parameter
def helper(number) -> None:
    reveal_type(number)  # revealed: number@helper

def test_it() -> None:
    helper("anything")
```

## a `.by` test module is collected too

A basedpython module transpiles to a `.py` of the same stem, so pytest collects it under exactly the
same naming conventions — and a `conftest.by` provides fixtures to it just as a `conftest.py` does.
Recognising only `.py` left every `.by` test file uncollected, so no parameter was injected and no
fixture mismatch was reported.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`conftest.by`:

```by
import pytest

@pytest.fixture
def shared() -> bytes:
    return b""
```

`test_based.by`:

```by
import pytest

@pytest.fixture
def number() -> int:
    return 3

@pytest.fixture
def label() -> str:
    return "x"

def test_injects(number, label, shared) -> None:
    reveal_type(number)  # revealed: int
    reveal_type(label)  # revealed: str
    reveal_type(shared)  # revealed: bytes

# error: [invalid-fixture-type] "Fixture `label` provides `str`, but the parameter is annotated `int`"
def test_mismatch(label: int) -> None:
    pass
```
