# pytest (mock stubs)

Hermetic pins for the *mechanism* of ty's dedicated pytest support, using minimal hand-written stubs
that mirror the shapes pytest ships inline: the `@pytest.fixture` decorator (defined in
`_pytest.fixtures`). The `external/pytest.md` suite checks the same behaviours — plus builtin
fixtures and `parametrize` — against the real package.

pytest fills a test or fixture parameter by *name* from a registry: the function's own module, then
the `conftest.py` chain, then the plugins the session registers — pytest's own, and those of
installed distributions. A parameter annotation that disagrees with the resolved fixture's type is
an error; the fixture's provided type is its return annotation, with a yield fixture's `Iterator[T]`
/ `Generator[T, ...]` unwrapped to `T`, or without one what its body returns, promoted as an
undeclared attribute's value is. An *unannotated* parameter takes that provided type instead of the
implicit `Unknown` an ordinary parameter would get.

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

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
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

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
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

def test_it(explicit, alias, named) -> None:
    reveal_type(explicit)  # revealed: bytes
    reveal_type(alias)  # revealed: str
    reveal_type(named)  # revealed: bool

def test_original_name(aliased) -> None:  # error: [unknown-fixture] "No fixture named `aliased` is defined"
    ...
```

A name imported from a module that does not resolve is no fixture, since pytest fails to import the
module that imports it:

`test_unresolved.py`:

```py
from unknown_module import unknown  # error: [import-not-found]

# error: [unknown-fixture] "No fixture named `unknown` is defined"
def test_it(unknown, other) -> None:  # error: [unknown-fixture] "No fixture named `other` is defined"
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
from values import plain, Plain, CONSTANT
from pkg import sub

def test_function(plain) -> None:  # error: [unknown-fixture] "No fixture named `plain` is defined"
    ...
def test_class(Plain) -> None:  # error: [unknown-fixture] "No fixture named `Plain` is defined"
    ...
def test_constant(CONSTANT) -> None:  # error: [unknown-fixture] "No fixture named `CONSTANT` is defined"
    ...
def test_module(sub) -> None:  # error: [unknown-fixture] "No fixture named `sub` is defined"
    ...
```

and one bound to what a call returns may hold a fixture of any name:

`test_computed.py`:

```py
from values import computed

def test_computed(computed, other) -> None:  # ok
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

    @pytest.fixture(name="renamed_at_runtime")
    def make_renamed() -> int:
        return 1

if sys.version_info >= (3, 99):
    @pytest.fixture
    def later_python() -> int:
        return 1

if sys.version_info[:2] < (3, 8):
    @pytest.fixture
    def earlier_python() -> int:
        return 1

def test_runtime(declared, runtime_only, renamed_at_runtime, later_python) -> None:  # no diagnostic
    ...

# error: [unknown-fixture] "No fixture named `earlier_python` is defined"
def test_earlier(earlier_python) -> None: ...
def test_other(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

A test class's fixtures are read the same way:

`test_runtime_only_class.py`:

```py
from typing import TYPE_CHECKING
import pytest

class TestGroup:
    if not TYPE_CHECKING:
        @pytest.fixture
        def class_runtime(self) -> int:
            return 1

        @pytest.fixture(name="class_renamed")
        def make_class_renamed(self) -> int:
            return 1

    def test_runtime(self, class_runtime, class_renamed) -> None:  # no diagnostic
        ...

    # error: [unknown-fixture] "No fixture named `other` is defined"
    def test_other(self, other) -> None: ...
```

The checker reads no name a decorator gives that is not spelled out where it does not reach, so such
a fixture may have any name, and no name the tests beside it request is reported:

`runtime_computed/conftest.py`:

```py
from typing import TYPE_CHECKING
import pytest

RUNTIME_NAME = "computed_at_runtime"

if not TYPE_CHECKING:
    @pytest.fixture(name=RUNTIME_NAME)
    def make_computed_at_runtime() -> int:
        return 1
```

`runtime_computed/test_computed.py`:

```py
def test_it(computed_at_runtime, anything) -> None:  # no diagnostic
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

A module that hands its own object to other code may get any attribute from it, whether it takes the
object out of `sys.modules` or imports itself:

`handed/helpers.py`:

```py
import pytest

def add(module: object) -> None:
    setattr(module, "given", pytest.fixture(lambda: 1))
```

`handed/test_subscript.py`:

```py
import sys
from handed.helpers import add

add(sys.modules[__name__])

def test_it(given) -> None:  # no diagnostic
    ...
```

`handed/test_get.py`:

```py
import sys
from handed.helpers import add

add(sys.modules.get(__name__))

def test_it(given) -> None:  # no diagnostic
    ...
```

`handed/test_named.py`:

```py
import sys
from types import ModuleType
from handed.helpers import add

this: ModuleType = sys.modules[__name__]
alias = this
add(alias)

def test_it(given) -> None:  # no diagnostic
    ...
```

`handed/test_in_function.py`:

```py
import sys
from handed.helpers import add

def register() -> None:
    this = sys.modules[__name__]

    def inner() -> None:
        add(this)

    inner()

register()

def test_it(given) -> None:  # no diagnostic
    ...
```

`handed/test_returned.py`:

```py
import sys
from handed.helpers import add

def this() -> object:
    return sys.modules[__name__]

add(this())

def test_it(given) -> None:  # no diagnostic
    ...
```

`handed/test_class_attribute.py`:

```py
import sys
from handed.helpers import add

class Registry:
    module = sys.modules[__name__]

add(Registry.module)

def test_it(given) -> None:  # no diagnostic
    ...
```

`handed/test_itself.py`:

```py
import handed.test_itself
from handed.helpers import add

add(handed.test_itself)

def test_it(given) -> None:  # no diagnostic
    ...
```

An attribute the module sets on itself has the name it spells:

`itself/test_itself.py`:

```py
import pytest
import itself.test_itself as this

setattr(this, "given", pytest.fixture(lambda: 1))

def test_it(given) -> None:  # no diagnostic
    ...
def test_other(other) -> None:  # error: [unknown-fixture] "No fixture named `other` is defined"
    ...
```

Reading the object gives it to nothing, and neither does handing on another module:

`only_read/helpers.py`:

```py
import pytest

def add(module: object) -> None:
    setattr(module, "given", pytest.fixture(lambda: 1))
```

`only_read/test_read.py`:

```py
import inspect
import sys

def describe() -> None:
    this = sys.modules[__name__]
    this.__name__
    getattr(this, "describe")
    inspect.getmembers(sys.modules[__name__])
    assert sys.modules.get(__name__) is not None

def test_it(given) -> None:  # error: [unknown-fixture] "No fixture named `given` is defined"
    ...
```

`only_read/test_other_module.py`:

```py
import json
import sys
from only_read.helpers import add

add(sys.modules["json"])
add(json)

def test_it(given) -> None:  # error: [unknown-fixture] "No fixture named `given` is defined"
    ...
```

`only_read/test_same_name.py`:

```py
import sys
from only_read.helpers import add

def describe() -> str:
    this = sys.modules[__name__]
    return this.__name__

def register(this: object) -> None:
    add(this)

def test_it(given) -> None:  # error: [unknown-fixture] "No fixture named `given` is defined"
    ...
```

Code that hands on whichever module it is given the name of says nothing about its own:

`only_read/test_any_module.py`:

```py
import sys

def loaded(name: str) -> object:
    module = sys.modules[name]
    return module

def test_it(given) -> None:  # error: [unknown-fixture] "No fixture named `given` is defined"
    ...
```

Neither does handing on a module of the standard library that is named as it is, wherever it is
imported:

`only_read/unittest.py`:

```py
import sys
from only_read.helpers import add

def register() -> None:
    import unittest

    def inner() -> None:
        add(unittest)

    inner()
    add(sys.modules["unittest"])
```

`only_read/test_named_as_stdlib.py`:

```py
from only_read.unittest import *

def test_it(given) -> None:  # error: [unknown-fixture] "No fixture named `given` is defined"
    ...
```

The builtins that only look at what they are given read it too, as do `inspect` and `mock.patch`,
which undoes what it sets, and asking whether it is true:

`only_read/test_standard_library.py`:

```py
import inspect
import sys
from unittest import mock

LIMIT = 1

def describe() -> str:
    this = sys.modules[__name__]
    if this and not isinstance(this, str):
        print(this, type(this))
    inspect.getsource(this)
    mock.patch.object(this, "LIMIT", 2)
    return f"{this}"

def test_it(given) -> None:  # error: [unknown-fixture] "No fixture named `given` is defined"
    ...
```

pytest has read the fixtures of every module by the time it runs a test or a fixture, so what a body
of either hands on gives the module none:

`only_read/test_in_test.py`:

```py
import pytest
import only_read.test_in_test
from only_read.helpers import add

@pytest.fixture
def patched() -> None:
    add(only_read.test_in_test)

def test_patched(patched: None) -> None:
    add(only_read.test_in_test)

def test_it(given) -> None:  # error: [unknown-fixture] "No fixture named `given` is defined"
    ...
```

A plain value written to an attribute is no fixture, and neither is a name of an enclosing function
that is spelled as one bound to the module elsewhere:

`only_read/test_flag.py`:

```py
import sys

def mark(name: str) -> None:
    module = sys.modules[name]
    setattr(module, "flag", True)
    this = sys.modules[__name__]
    setattr(this, "flag", True)

def test_it(given) -> None:  # error: [unknown-fixture] "No fixture named `given` is defined"
    ...
```

`only_read/test_enclosing.py`:

```py
import sys
from only_read.helpers import add

def describe() -> str:
    module = sys.modules[__name__]
    return module.__name__

def each(modules: list[object]) -> None:
    for module in modules:
        def inner() -> None:
            add(module)

        inner()

def test_it(given) -> None:  # error: [unknown-fixture] "No fixture named `given` is defined"
    ...
```

A module that hands itself on where pytest has yet to read its fixtures may still get any, also
where the call is of its own `print`:

`handed/test_own_print.py`:

```py
import sys
from handed.helpers import add as print

def pytest_configure() -> None:
    print(sys.modules[__name__])

def test_it(given) -> None:  # no diagnostic
    ...
```

A test function the module calls itself runs where it is called:

`handed/test_called.py`:

```py
import sys
from handed.helpers import add

def testing_registry() -> None:
    add(sys.modules[__name__])

testing_registry()

def test_it(given) -> None:  # no diagnostic
    ...
```

A parameter spelled as a function that only reads is whatever the function is called with:

`handed/test_parameter.py`:

```py
import sys
from collections.abc import Callable
from inspect import getsource
from handed.helpers import add

def register(getsource: Callable[[object], object]) -> None:
    def inner() -> None:
        getsource(sys.modules[__name__])

    inner()

register(add)

def test_it(given) -> None:  # no diagnostic
    ...
```

What a function binds to a name with `global` says nothing about the name in another function:

`handed/test_dropped.py`:

```py
import sys
from handed.helpers import add

this = sys.modules[__name__]

def drop() -> None:
    global this
    this = None
    assert this is None

def register() -> None:
    add(this)

register()
drop()

def test_it(given) -> None:  # no diagnostic
    ...
```

A loop brings around what its body binds:

`handed/test_loop.py`:

```py
import sys
from handed.helpers import add

this = None
for _ in range(2):
    if this is not None:
        add(this)
    this = sys.modules[__name__]

def test_it(given) -> None:  # no diagnostic
    ...
```

A pattern may bind the object too:

`handed/test_pattern.by`:

```by
import sys
from handed.helpers import add

if let module := sys.modules[__name__]:
    add(module)

def test_it(given) -> None:  # no diagnostic
    ...
```

A string written to `pytest_plugins` names a plugin, whose fixtures are not read:

`plugged/registry.py`:

```py
import pytest

@pytest.fixture
def given() -> int:
    return 1
```

`plugged/conftest.py`:

```py
globals()["pytest_plugins"] = "plugged.registry"
```

`plugged/test_plugged.py`:

```py
def test_it(given) -> None:  # no diagnostic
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

A `globals` the module binds itself is not the builtin, and what it gives is not the module's
namespace:

`shadowed/conftest.py`:

```py
import pytest

def make() -> int:
    return 1

namespace: dict[str, object] = {}

def globals() -> dict[str, object]:
    return namespace

globals()["first"] = pytest.fixture(make)
globals().update(second=pytest.fixture(make))
```

`shadowed/test_shadowed.py`:

```py
def test_it(first) -> None:  # error: [unknown-fixture] "No fixture named `first` is defined"
    ...
def test_other(anything) -> None:  # error: [unknown-fixture] "No fixture named `anything` is defined"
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

## A branch for the configured python version

`sys.version_info` is a tuple of five, so it is greater than a tuple of two that it agrees with: the
configured version, which is the earliest the tests may run on, runs neither branch below, nor does
any later version:

```toml
[environment]
python = "/.venv"
python-version = "3.13"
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
import sys
import pytest

if sys.version_info <= (3, 13):
    @pytest.fixture
    def older() -> int:
        return 1

if sys.version_info > (3, 13):
    pass
else:
    @pytest.fixture
    def older_still() -> int:
        return 1

if sys.version_info[:1] < (3,):
    @pytest.fixture
    def python_two() -> int:
        return 1
```

`sys.version_info` is read through what the names it is spelled with resolve to, so an alias of the
module is read too:

`aliased_conftest/conftest.py`:

```py
import sys as system
import pytest

if system.version_info < (3, 0):
    @pytest.fixture
    def python_two_again() -> int:
        return 1
```

`aliased_conftest/test_aliased_version.py`:

```py
def test_python_two_again(python_two_again) -> None:  # error: [unknown-fixture] "No fixture named `python_two_again` is defined"
    ...
```

`test_versions.py`:

```py
def test_older(older) -> None:  # error: [unknown-fixture] "No fixture named `older` is defined"
    ...
def test_older_still(older_still) -> None:  # error: [unknown-fixture] "No fixture named `older_still` is defined"
    ...
def test_python_two(python_two) -> None:  # error: [unknown-fixture] "No fixture named `python_two` is defined"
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

A `conftest.py` that holds the fixture serves it to the tests it applies to:

`holding/test_declares.py`:

```py
import pytest

@pytest.fixture
def declared_in_test(from_conftest) -> int:  # ok
    return 1
```

`holding/sub/conftest.py`:

```py
import pytest

from holding.test_declares import declared_in_test

@pytest.fixture
def from_conftest() -> int:
    return 1
```

`holding/sub/test_uses.py`:

```py
def test_uses(declared_in_test: int) -> None: ...
```

Only a module pytest collects tests from holds a test that could ask, so neither a module that is
not a test module nor a test module in a directory pytest does not look in serves the fixture:

`tests/collected/conftest.py`:

```py
import pytest

@pytest.fixture
def needs_helper(helper_only) -> int:  # error: [unknown-fixture] "No fixture named `helper_only` is defined"
    return 1

@pytest.fixture
def needs_built(built_only) -> int:  # error: [unknown-fixture] "No fixture named `built_only` is defined"
    return 1
```

`tests/collected/helpers.py`:

```py
import pytest

@pytest.fixture
def helper_only() -> int:
    return 1
```

`tests/collected/build/test_built.py`:

```py
import pytest

@pytest.fixture
def built_only() -> int:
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

A mark's error is reported once, whichever tests it is raised for:

`test_every_test.py`:

```py
import pytest

# error: [invalid-parametrize] "`test_first` uses no argument `x` to parametrize"
pytestmark = [pytest.mark.parametrize("x", [1])]

def test_first() -> None: ...
def test_second() -> None: ...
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
# error: [cyclic-fixture-dependency] "Fixture `own` requests itself, with no fixture of that name further out for it to override"
def own(own) -> int:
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

## A fixture requests only fixtures of its own scope or a wider one

pytest fails every test that uses a fixture which requests a fixture of a narrower scope, with a
`ScopeMismatch`. The request is reported at the parameter, naming each fixture it resolves to for
the tests that may use the fixture: here a test of `indirect/test_indirect.py`, which may look any
fixture up through `request`, is given that module's `per_test`. A fixture of the same scope or a
wider one, and `request`, may be requested from any scope:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import FixtureRequest as FixtureRequest
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ("tmpdir",)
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

class FixtureRequest:
    param: Any
    def getfixturevalue(self, argname: str) -> Any: ...

class FixtureFunctionDefinition:
    def __call__(self, *args: Any, **kwargs: Any) -> Any: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: Any = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: Any = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`/.venv/<path-to-site-packages>/_pytest/tmpdir.py`:

```py
import pytest

@pytest.fixture
def tmp_path() -> bytes:
    return b""
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def per_test() -> int:
    return 1

@pytest.fixture(scope="module")
def per_module() -> int:
    return 1

@pytest.fixture(scope="session")
# snapshot: fixture-scope-mismatch
def shared(per_test) -> int:
    return per_test

@pytest.fixture(scope="session")
# error: [fixture-scope-mismatch] "`session`-scoped fixture `shared_path` requests `tmp_path`, a `function`-scoped fixture"
def shared_path(tmp_path) -> bytes:
    return tmp_path

@pytest.fixture(scope="class")
def per_class(per_module) -> int:  # ok
    return per_module

@pytest.fixture(scope="session")
def shared_request(request) -> int:  # ok
    return 1
```

```snapshot
error[fixture-scope-mismatch]: `session`-scoped fixture `shared` requests `per_test`, a `function`-scoped fixture
  --> src/conftest.py:13:12
   |
13 | def shared(per_test) -> int:
   |            ^^^^^^^^
   |
  ::: src/conftest.py:4:5
   |
 4 | def per_test() -> int:
   |     -------- `per_test` is defined here with scope `function`
   |
  ::: src/indirect/test_indirect.py:4:5
   |
 4 | def per_test() -> int:
   |     -------- `per_test` is defined here with scope `function`
info: pytest fails every test that uses the fixture with a `ScopeMismatch`: a fixture can only request fixtures of its own scope or a wider one
```

`test_scopes.py`:

```py
def test_shared(shared, shared_path, per_class, shared_request) -> None: ...
```

A scope is read where its type is a single scope name. A scope pytest asks a callable for, or one
whose type is a wider `str`, is not known until pytest runs, and leaves the requests unreported:

`dynamic/conftest.py`:

```py
from typing import Final

import pytest

SCOPE: Final = "session"

def pick() -> str:
    return "session"

@pytest.fixture
def per_test() -> int:
    return 1

@pytest.fixture(scope=SCOPE)
def through_final(per_test) -> int:  # error: [fixture-scope-mismatch]
    return per_test

@pytest.fixture(scope=pick())
def through_call(per_test) -> int:  # ok
    return per_test

@pytest.fixture(scope=lambda fixture_name, config: "session")
def through_callable(per_test) -> int:  # ok
    return per_test
```

`dynamic/test_dynamic.py`:

```py
def test_dynamic(through_final, through_call, through_callable) -> None: ...
```

A request is resolved as pytest resolves it for the tests that may use the fixture, so an override
in a `conftest.py` further in decides the scope the request meets. A request that meets a narrower
fixture for some of those tests and not for others is not reported, and neither is one whose
override in a `conftest.py` widens a plugin's fixture:

`layers/conftest.py`:

```py
import pytest

@pytest.fixture(scope="session")
def database() -> str:
    return "shared"

@pytest.fixture(scope="session")
def asks_database(database) -> str:  # ok
    return database

@pytest.fixture(scope="session")
def tmp_path() -> str:
    return "shared"

@pytest.fixture(scope="session")
def asks_tmp_path(tmp_path) -> str:  # ok
    return tmp_path
```

`layers/test_layers.py`:

```py
def test_layers(asks_database, asks_tmp_path) -> None: ...
```

`layers/strict/conftest.py`:

```py
import pytest

@pytest.fixture
def database() -> str:
    return "per test"

@pytest.fixture(scope="session")
# error: [fixture-scope-mismatch] "`session`-scoped fixture `migrated` requests `database`, a `function`-scoped fixture"
def migrated(database) -> str:
    return database
```

`layers/strict/test_strict.py`:

```py
def test_strict(migrated, asks_database) -> None: ...
```

A `parametrize` mark that passes the requesting fixture a parameter indirectly may give it the
narrower scope it declares with `scope`, so a fixture any test passes a parameter that way is not
reported:

`indirect/test_indirect.py`:

```py
import pytest

@pytest.fixture
def per_test() -> int:
    return 1

@pytest.fixture(scope="session")
def configured(request, per_test) -> int:  # ok
    return request.param + per_test

@pytest.mark.parametrize("configured", [1], indirect=True, scope="function")
def test_configured(configured) -> None: ...
```

## Fixtures that request each other in a cycle

pytest fails every test that uses a fixture whose requests lead back to it with a recursive
dependency error. pytest blames the request that closes the cycle as the test entered it, which
differs from test to test, so every request on the cycle is reported. A fixture that only leads into
a cycle is not:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import FixtureRequest as FixtureRequest
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ("tmpdir",)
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

class FixtureRequest:
    param: Any
    def getfixturevalue(self, argname: str) -> Any: ...

class FixtureFunctionDefinition:
    def __call__(self, *args: Any, **kwargs: Any) -> Any: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: Any = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: Any = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_cycle.py`:

```py
import pytest

@pytest.fixture
# snapshot: cyclic-fixture-dependency
def ping(pong) -> int:
    return 1

@pytest.fixture
def pong(ping) -> int:  # error: [cyclic-fixture-dependency] "Fixture `pong` requests `ping`, which requests `pong` in turn"
    return 2

@pytest.fixture
def first(second) -> int:  # error: [cyclic-fixture-dependency] "Fixture `first` requests `second`, which leads back to `first`"
    return 1

@pytest.fixture
def second(third) -> int:  # error: [cyclic-fixture-dependency]
    return 1

@pytest.fixture
def third(first) -> int:  # error: [cyclic-fixture-dependency]
    return 1

@pytest.fixture
def leads_in(ping) -> int:  # ok
    return 1

def test_cycle(ping, first, leads_in) -> None: ...
```

```snapshot
error[cyclic-fixture-dependency]: Fixture `ping` requests `pong`, which requests `ping` in turn
 --> src/test_cycle.py:5:10
  |
5 | def ping(pong) -> int:
  |          ^^^^
info: pytest fails every test that uses the fixture with a recursive dependency error
```

A long cycle is shown by its ends:

`test_long_cycle.py`:

```py
import pytest

@pytest.fixture
# snapshot: cyclic-fixture-dependency
def link0(link1) -> int:
    return 1

@pytest.fixture
def link1(link2) -> int:  # error: [cyclic-fixture-dependency]
    return 1

@pytest.fixture
def link2(link3) -> int:  # error: [cyclic-fixture-dependency]
    return 1

@pytest.fixture
def link3(link4) -> int:  # error: [cyclic-fixture-dependency]
    return 1

@pytest.fixture
def link4(link5) -> int:  # error: [cyclic-fixture-dependency]
    return 1

@pytest.fixture
def link5(link6) -> int:  # error: [cyclic-fixture-dependency]
    return 1

@pytest.fixture
def link6(link7) -> int:  # error: [cyclic-fixture-dependency]
    return 1

@pytest.fixture
def link7(link8) -> int:  # error: [cyclic-fixture-dependency]
    return 1

@pytest.fixture
def link8(link0) -> int:  # error: [cyclic-fixture-dependency]
    return 1

def test_long_cycle(link0) -> None: ...
```

```snapshot
error[cyclic-fixture-dependency]: Fixture `link0` requests `link1`, which leads back to `link0`
 --> src/test_long_cycle.py:5:11
  |
5 | def link0(link1) -> int:
  |           ^^^^^
info: the requests run `link0` -> `link1` -> `link2` -> ... 4 more ... -> `link7` -> `link8` -> `link0`
info: pytest fails every test that uses the fixture with a recursive dependency error
```

A fixture that requests its own name is handed the fixture of that name further out, which it
overrides. Only with none further out is the request a cycle:

`conftest.py`:

```py
import pytest

@pytest.fixture
def value() -> int:
    return 1
```

`test_own_name.py`:

```py
import pytest

@pytest.fixture
def value(value) -> int:  # ok
    return value + 1

@pytest.fixture
# error: [cyclic-fixture-dependency] "Fixture `selfish` requests itself, with no fixture of that name further out for it to override"
def selfish(selfish) -> int:
    return 1

def test_own_name(value, selfish) -> None: ...
```

A name a `parametrize` mark passes directly sets up no fixture of that name, so a fixture of that
name requesting itself never runs for that test:

`test_parametrized_own_name.py`:

```py
import pytest

@pytest.fixture
def passed(passed) -> int:  # ok
    return passed

@pytest.mark.parametrize("passed", [1])
def test_passed(passed) -> None: ...
```

A conftest fixture that overrides a plugin's fixture of its name may request it too:

`/.venv/<path-to-site-packages>/_pytest/tmpdir.py`:

```py
import pytest

@pytest.fixture
def tmp_path() -> bytes:
    return b""
```

`plugin/conftest.py`:

```py
import pytest

@pytest.fixture
def tmp_path(tmp_path) -> bytes:  # ok
    return tmp_path
```

`plugin/test_plugin.py`:

```py
def test_plugin(tmp_path) -> None: ...
```

A conftest fixture's requests resolve against each test that uses it, so a request is a cycle only
where it is one for every module whose tests may use the fixture. Here `config` meets the `app` of
`test_app.py` in a cycle, and the `app` of `test_other.py` without one, so only `app`'s request is
reported:

`layers/conftest.py`:

```py
import pytest

@pytest.fixture
def config(app) -> str:  # ok
    return "config"
```

`layers/test_app.py`:

```py
import pytest

@pytest.fixture
def app(config) -> str:  # error: [cyclic-fixture-dependency] "Fixture `app` requests `config`, which requests `app` in turn"
    return "app"

def test_app(app) -> None: ...
```

`layers/test_other.py`:

```py
import pytest

@pytest.fixture
def app() -> str:
    return "app"

def test_config(config) -> None: ...
```

## A plugin registered as pytest runs may provide fixtures

pytest reads the fixtures of a plugin a `conftest.py` registers with the plugin manager as it is
registered, so a fixture that plugin's class declares may be found for a request, or be overridden
by a fixture of its name. Where it stands among the other plugins is not known, so a request of such
a name is neither an unknown fixture nor a cycle. A name the registered plugin does not provide is
looked up as before:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    pluginmanager: PytestPluginManager
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable

class FixtureFunctionDefinition:
    def __call__(self, *args: Any, **kwargs: Any) -> Any: ...

def fixture(function: Callable[..., Any]) -> FixtureFunctionDefinition: ...
```

`registered_plugin.py`:

```py
import pytest

class Plugin:
    @pytest.fixture
    def registered(self) -> int:
        return 1
```

`conftest.py`:

```py
import registered_plugin

def pytest_configure(config):
    config.pluginmanager.register(registered_plugin.Plugin())
```

`test_registered.py`:

```py
import pytest

@pytest.fixture
def registered(registered) -> int:  # ok
    return registered + 1

def test_registered(registered) -> None: ...
def test_missing(missing) -> None: ...  # error: [unknown-fixture]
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

A patch of a class patches each of its methods whose name starts with `patch.TEST_PREFIX`, `"test"`,
which then takes the mocks of the class's patches too:

`test_patched_class.py`:

```py
import os
import pytest
from unittest.mock import patch

@pytest.fixture
def number() -> int:
    return 1

@patch("os.getcwd")
class TestPatched:
    @patch.object(os, "listdir")
    # error: [unknown-fixture] "No fixture named `missing` is defined"
    def test_both(self, listdir, getcwd, number, missing) -> None:
        reveal_type(number)  # revealed: int

@patch("os.getcwd", "/")
class TestReplaced:
    def test_replaced(self, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        ...
```

A patch of a class patches the `test*` methods it inherits too. The number of mocks a subclass's
patches pass an inherited method is not read, so under the subclass any parameter it passes by
position may be one of them:

`patched_base.py`:

```py
class PatchedBase:
    # error: [unknown-fixture] "No fixture named `also_missing` is defined"
    def test_inherited(self, getcwd, missing, *, also_missing) -> None: ...
```

`test_patched_subclass.py`:

```py
from unittest.mock import patch

from patched_base import PatchedBase

@patch("os.getcwd")
class TestPatchedSubclass(PatchedBase):
    pass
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

`test_decorated.py`:

```py
import pytest
from typing import Callable, TypeVar
from unittest.mock import patch

F = TypeVar("F")

@pytest.fixture
def number() -> int:
    return 1

def identity(function: F) -> F:
    return function

def replace(function: Callable[..., object]) -> Callable[..., object]:
    return function

@identity
# error: [unverifiable-fixture-type] "where a decorator of `test_identity` that is not read may apply a mark passing `number`"
def test_identity(number, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    reveal_type(number)  # revealed: int

@replace
def test_replaced(number, missing) -> None:  # ok
    reveal_type(number)  # revealed: number@test_replaced
```

A decorator that is not annotated is read for what it gives back too:

`test_passthrough.py`:

```py
import pytest

@pytest.fixture
def number() -> int:
    return 1

def passthrough(function):
    return function

@passthrough
# error: [unverifiable-fixture-type] "where a decorator of `test_passthrough` that is not read may apply a mark passing `number`"
def test_passthrough(number, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    reveal_type(number)  # revealed: int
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

`typing.override`, `typing.final`, `typing.no_type_check` and `abc.abstractmethod` give back
whatever they are given, a patched function or a `staticmethod` as much as a `def`:

`test_given_back.py`:

```py
from typing import final
from unittest.mock import patch

import pytest

class TestGivenBack:
    @final
    @patch("os.getcwd")
    def test_patched(self, getcwd, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        ...
    @final
    @staticmethod
    def test_static(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        ...
    @pytest.fixture
    @final
    @staticmethod
    def held(missing) -> int:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        return 1
```

So does a modifier of a `.by` method:

`test_modifiers.by`:

```by
import pytest

class TestModified:
    @pytest.fixture
    public def opened(self, missing) -> int:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        return 1

    @pytest.fixture
    final static def held(missing) -> int:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        return 1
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

## `__test__` decides over a test's name

pytest leaves out a function or class whose `__test__` is falsy, and collects one whose `__test__`
is `True` itself whatever its name. A function's flag is read where the module or class body that
binds it assigns one:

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

`test_flags.py`:

```py
def test_left_out(missing) -> None:  # no diagnostic
    ...

test_left_out.__test__ = False  # error: [missing-attribute]

def check_thing(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...

check_thing.__test__ = True  # error: [missing-attribute]

class TestLeftOut:
    __test__ = False

    def test_method(self, missing) -> None:  # no diagnostic
        ...

class Helper:
    __test__ = True

    def test_method(self, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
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

## An override in `addopts` leaves only the option it changes unknown

pytest 9.2 applies an `-o` of `addopts` to the configuration's options, while earlier versions do
not, so an option it changes is not known. The other options still are. pytest 9.2 reads the
overrides from a parse it makes before the plugins of the `pytest11` entry points load, which knows
none of their options: an argument that starts with one, such as xdist's `-nauto`, holds no `-o`
there.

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

`pytest.ini`:

```text
[pytest]
addopts = -nauto -dopython_functions=check -o python_classes=Check
```

`test_things.py`:

```py
def test_function(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...

class TestGroup:
    def test_method(self, missing) -> None:  # no diagnostic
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
method, and a class's `pytestmark` or `pytest_generate_tests` method may supply any.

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

`typing.final` gives back the class it marks, and a modifier of a `.by` class wraps none of its
methods, so they supply nothing:

`test_final.py`:

```py
from typing import final

import pytest

@pytest.fixture
def number() -> int:
    return 1

@final
class TestFinal:
    def test_it(self, number, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        reveal_type(number)  # revealed: int
```

`test_modifiers.by`:

```by
import pytest

@pytest.fixture
def number() -> int:
    return 1

final class TestFinal:
    def test_it(self, number, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        reveal_type(number)  # revealed: int
```

Any other class decorator may wrap the methods and pass them anything. Its type does not say what it
does to them, even where it declares that it returns the class it is given: such a decorator may
mark each method as `parametrize` does.

`test_other_decorators.py`:

```py
from typing import TypeVar

import pytest

T = TypeVar("T")

def with_cases(cls: T) -> T:
    return cls

@pytest.fixture
def number() -> int:
    return 1

@with_cases
class TestDecorated:
    def test_it(self, number, missing) -> None:  # ok
        reveal_type(number)  # revealed: number@test_it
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
def fixture(
    function: Callable[..., Any], *, scope: str = ..., name: str | None = None, autouse: bool = False
) -> FixtureFunctionDefinition: ...
@overload
def fixture(
    function: None = ..., *, scope: str = ..., name: str | None = None, autouse: bool = False
) -> FixtureFunctionMarker: ...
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

The fixture's type reaches past the body: an attribute assigned from a parameter pytest fills holds
that fixture's type wherever it is read, as in the usual autouse setup fixture and in a test of a
generic class:

`test_attributes.py`:

```py
from typing import Generic, TypeVar

import pytest

M = TypeVar("M")

class Database: ...

@pytest.fixture
def db() -> Database:
    return Database()

class TestAttributes:
    @pytest.fixture(autouse=True)
    def setup(self, db):
        self.db = db

    def test_reads(self) -> None:
        reveal_type(self.db)  # revealed: Database

class TestGeneric(Generic[M]):
    def test_assigns(self, db) -> None:
        self.seen = db

    def test_reads(self) -> None:
        reveal_type(self.seen)  # revealed: Database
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

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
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

## A fixture method's requests take the fixtures of its class

pytest calls a fixture method bound to an instance of the class it collects tests under, so the
receiver is no request, and the other parameters find the fixtures of the class. This holds where a
`conftest.py` binds a value that may be a fixture of any name, as pytest before 8.4 takes any object
carrying a fixture marker for one, which would leave a request of the receiver unknown:

### Where `fixture` returns a fixture definition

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
from typing import Any, Callable

class FixtureFunctionDefinition: ...

def fixture(function: Callable[..., Any]) -> FixtureFunctionDefinition: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`conftest.py`:

```py
import pytest

class Registry: ...

registry = Registry()

@pytest.fixture
def flow(session) -> int:
    return 1
```

`test_sibling.py`:

```py
import pytest

class TestSibling:
    @pytest.fixture
    def base(self) -> int:
        return 1

    @pytest.fixture
    def derived(self, base):
        reveal_type(base)  # revealed: int
        return base + 1

    def test_derived(self, derived) -> None:
        reveal_type(derived)  # revealed: int
```

A fixture of the class that asks for nothing sets up no fixture it overrides, so a fixture that
requests it is passed what the class gives, whatever the conftest's `flow` asks for:

`test_flow.py`:

```py
import pytest

class Flow: ...

class TestPrepare:
    @pytest.fixture
    def flow(self) -> Flow:
        return Flow()

    @pytest.fixture
    def deployment(self, flow) -> Flow:  # ok
        reveal_type(flow)  # revealed: Flow
        return flow

    def test_both(self, deployment, flow) -> None: ...
```

### Where `fixture` returns the function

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
from typing import Callable, TypeVar

F = TypeVar("F", bound=Callable[..., object])

def fixture(function: F) -> F: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`conftest.py`:

```py
import pytest

class Registry: ...

registry = Registry()

@pytest.fixture
def flow(session) -> int:
    return 1
```

`test_sibling.py`:

```py
import pytest

class TestSibling:
    @pytest.fixture
    def base(self) -> int:
        return 1

    @pytest.fixture
    def derived(self, base):
        reveal_type(base)  # revealed: int
        return base + 1

    def test_derived(self, derived) -> None:
        reveal_type(derived)  # revealed: int
```

A fixture of the class that asks for nothing sets up no fixture it overrides, so a fixture that
requests it is passed what the class gives, whatever the conftest's `flow` asks for:

`test_flow.py`:

```py
import pytest

class Flow: ...

class TestPrepare:
    @pytest.fixture
    def flow(self) -> Flow:
        return Flow()

    @pytest.fixture
    def deployment(self, flow) -> Flow:  # ok
        reveal_type(flow)  # revealed: Flow
        return flow

    def test_both(self, deployment, flow) -> None: ...
```

## A fixture's requests take what its home gives them

pytest looks a fixture's requests up from the test that uses the fixture, not from where the fixture
is declared, so a request may find a different fixture for each test. The fixture's body is typed
with what its home gives it: the module and classes it is written in, the `conftest.py` files above
them and the plugins. What a test elsewhere gives the name, by a fixture that overrides it or by
parametrizing it, does not change the type the body reads; pytest's setup of each test that uses the
fixture is checked against it instead, and a value it does not admit is reported.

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

`/.venv/<path-to-site-packages>/_pytest/tmpdir.py`:

```py
import pytest

@pytest.fixture
def tmp_path() -> bytes:
    return b""
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ("tmpdir",)
builtin_plugins = {*default_plugins, "pytester"}
```

The only test that uses `client` sees a `backend` that overrides the `conftest.py` one, but
`client`'s home sees the `conftest.py` fixture. A parameter annotated with what the tests give it
takes that type instead:

`overridden/conftest.py`:

```py
import pytest

@pytest.fixture
def backend() -> int:
    return 1

@pytest.fixture
# error: [inconsistent-fixture-type] "Fixture `client` is set up for `test_client` collected under `overridden/test_overridden.py`, where `backend` provides `str`, but its body was typed with `int`"
def client(backend) -> None:
    reveal_type(backend)  # revealed: int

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

Tests that see different fixtures of the name do not widen it either:

`widened/conftest.py`:

```py
import pytest

@pytest.fixture
def backend() -> int:
    return 1

@pytest.fixture
# error: [inconsistent-fixture-type] "where `backend` provides `str`, but its body was typed with `int`"
def client(backend) -> None:
    reveal_type(backend)  # revealed: int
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

Nor does a test module that overrides `backend` but uses nothing that asks for it:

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

A class's fixture overrides the module's for the tests of the class, but not where a fixture written
outside the class is typed:

`test_class_override.py`:

```py
import pytest

@pytest.fixture
def backend() -> int:
    return 1

@pytest.fixture
# error: [inconsistent-fixture-type] "collected under `test_class_override.py::TestClient`, where `backend` provides `str`"
def client(backend) -> None:
    reveal_type(backend)  # revealed: int

class TestClient:
    @pytest.fixture
    def backend(self) -> str:
        return ""

    def test_client(self, client) -> None: ...
```

A name a test's mark or its module's `pytest_generate_tests` parametrizes directly is passed to the
fixtures it uses too, as whatever the parametrization holds. Where the fixture is written, the name
is still the fixture's:

`test_parametrized.py`:

```py
import pytest

@pytest.fixture
def backend() -> int:
    return 1

@pytest.fixture
# error: [inconsistent-fixture-type] "Fixture `client` is set up for `test_client` collected under `test_parametrized.py`, where `parametrize` passes `backend` `Literal[""]`, but its body was typed with `int`"
def client(backend) -> None:
    reveal_type(backend)  # revealed: int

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
# error: [unverifiable-fixture-type] "Fixture `client` is set up for `test_client` collected under `generated/test_generated.py`, where a `pytest_generate_tests` hook of `generated/test_generated.py` may parametrize `backend`, so `backend` cannot be verified against `int`, the type its body was typed with"
def client(backend) -> None:
    reveal_type(backend)  # revealed: int
```

`generated/test_generated.py`:

```py
def pytest_generate_tests(metafunc):
    if "client" in metafunc.fixturenames:
        metafunc.parametrize("backend", [""])

def test_client(client) -> None: ...
```

A `conftest.py` fixture may ask for a fixture that each directory below it declares for itself. Its
home sees none, so the parameter is left unknown, and each test that uses the fixture finds one:

`each/conftest.py`:

```py
import pytest

@pytest.fixture
def client(app) -> None:
    reveal_type(app)  # revealed: app@client
```

`each/a/conftest.py`:

```py
import pytest

@pytest.fixture
def app() -> int:
    return 1
```

`each/a/test_a.py`:

```py
def test_client(client) -> None: ...
```

`each/b/conftest.py`:

```py
import pytest

@pytest.fixture
def app() -> str:
    return ""
```

`each/b/test_b.py`:

```py
def test_client(client) -> None: ...
```

pytest looks a name up stepping outward past each fixture of the name it is already setting up, so
which fixture a request finds may depend on the order pytest makes the requests in. Here `helper`
finds the `conftest.py` `db` when the override of `db` asks for it, but the override itself when a
test asks for `helper` first, which pytest fails as a recursive dependency. Its `db` is left
unknown, while the override's own `db` is the one it overrides:

`order/conftest.py`:

```py
import pytest

@pytest.fixture
def db() -> int:
    return 1
```

`order/test_order.py`:

```py
import pytest

@pytest.fixture
def helper(db):
    reveal_type(db)  # revealed: db@helper
    return db

@pytest.fixture
def db(db, helper) -> str:
    reveal_type(db)  # revealed: int
    return ""

def test_db(db) -> None:
    reveal_type(db)  # revealed: str
```

A fixture that provides `Never`, such as a base fixture that raises for each test module to
override, gives no value, so a parameter it would fill where it is written is left unknown:

`never/conftest.py`:

```py
import pytest

@pytest.fixture
def backend():
    raise NotImplementedError

@pytest.fixture
def client(backend) -> None:
    reveal_type(backend)  # revealed: backend@client
```

`never/test_memory.py`:

```py
import pytest

@pytest.fixture
def backend() -> str:
    return ""

def test_client(client, backend) -> None:
    reveal_type(backend)  # revealed: str
```

pytest reads a module that is neither a test module nor a `conftest.py`, such as one test modules
import fixtures from, as no node of its own, so a fixture written there sees only the fixtures of
plugins. A request of any other name is left unknown:

`helpers/conftest.py`:

```py
import pytest

@pytest.fixture
def backend() -> int:
    return 1
```

`helpers/shared_fixtures.py`:

```py
import pytest

@pytest.fixture
def workspace(tmp_path, backend) -> None:
    reveal_type(tmp_path)  # revealed: bytes
    reveal_type(backend)  # revealed: backend@workspace
```

`helpers/test_workspace.py`:

```py
from helpers.shared_fixtures import workspace

def test_workspace(workspace) -> None: ...
```

## A test collected under several nodes is typed where it is written

pytest collects a test method again under every test class that inherits it, and a test function or
class again in every test module that holds it, imported or not. It looks the test's requests up
from each, and a request one of them leaves unanswered is reported, but the test's body is typed
with what its home gives it: the module and classes it is written in.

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

`TestStr::test_impl` is given the `str` its class overrides `impl` with, which its body, written in
`TestBase`, does not see. pytest's setup of the test there is checked against the body's type:

`test_inherited.py`:

```py
import pytest

class TestBase:
    @pytest.fixture
    def impl(self) -> int:
        return 1

    # snapshot: inconsistent-fixture-type
    def test_impl(self, impl) -> None:
        reveal_type(impl)  # revealed: int

class TestStr(TestBase):
    @pytest.fixture
    # error: [incompatible-method-override] "Invalid override of fixture `impl`: Provides `str`, where `TestBase.impl` provides `int`"
    def impl(self) -> str:
        return ""
```

```snapshot
error[inconsistent-fixture-type]: `test_impl` is collected under `test_inherited.py::TestStr`, where `impl` provides `str`, but its body was typed with `int`
  --> src/test_inherited.py:9:25
   |
 9 |     def test_impl(self, impl) -> None:
   |                         ^^^^
10 |         reveal_type(impl)  # revealed: int
11 |
12 | class TestStr(TestBase):
   |       ------- pytest collects the test through this name
13 |     @pytest.fixture
14 |     # error: [incompatible-method-override] "Invalid override of fixture `impl`: Provides `str`, where `TestBase.impl` provides `int`"
15 |     def impl(self) -> str:
   |         ---- the `impl` pytest finds there
```

A test module that imports a test class or a test function collects it again, with its own fixtures,
which do not change the type either, and are checked against it:

`test_defining.py`:

```py
import pytest

@pytest.fixture
def value() -> int:
    return 1

class TestShared:
    # error: [inconsistent-fixture-type] "`test_method` is collected under `test_importing.py::TestShared`, where `value` provides `str`"
    def test_method(self, value) -> None:
        reveal_type(value)  # revealed: int

# error: [inconsistent-fixture-type] "`test_function` is collected under `test_importing.py`, where `value` provides `str`"
def test_function(value) -> None:
    reveal_type(value)  # revealed: int
```

`test_importing.py`:

```py
import pytest

from test_defining import TestShared, test_function

@pytest.fixture
def value() -> str:
    return ""
```

A module pytest does not collect itself, such as a module of shared tests that test modules bring in
with `from helpers import *`, is not a test module, so its functions are not tests where they are
written. pytest collects them in each test module that holds them, which is checked the same way:

`helpers.py`:

```py
# error: [inconsistent-fixture-type] "`test_helper` is collected under `test_star.py`, where `value` provides `str`, but its body was typed with `int`"
def test_helper(value: int) -> None: ...
```

`test_star.py`:

```py
import pytest

from helpers import *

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
error[unknown-fixture]: No fixture named `only_in_subclass` is defined for the test collected under `test_abstract.py::TestAbstract`
 --> src/test_abstract.py:5:25
  |
3 | class TestAbstract:
  |       ------------ pytest collects the test through this name
4 |     # snapshot: unknown-fixture
5 |     def test_impl(self, only_in_subclass) -> None: ...
  |                         ^^^^^^^^^^^^^^^^
```

The node is named as pytest names it, by the module's path and the name it finds the class by, which
an import may give it:

`test_picking.py`:

```py
from test_defining_local import TestLocal as TestPick
```

`test_defining_local.py`:

```py
import pytest

@pytest.fixture
def local() -> int:
    return 1

class TestLocal:
    # snapshot: unknown-fixture
    def test_impl(self, local) -> None: ...
```

```snapshot
error[unknown-fixture]: No fixture named `local` is defined for the test collected under `test_picking.py::TestPick`
 --> src/test_defining_local.py:9:25
  |
9 |     def test_impl(self, local) -> None: ...
  |                         ^^^^^
  |
 ::: src/test_picking.py:1:33
  |
1 | from test_defining_local import TestLocal as TestPick
  |                                 --------------------- pytest collects the test through this name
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

## What pytest passes a test where it collects it is checked as pytest sets the test up

Each test pytest runs is set up as pytest sets it up: it requests the names the test uses in its
order, and each fixture it sets up requests its own names as it is set up. What each parameter of
the test, and of every fixture set up for it, is passed there is checked against the type its body
was typed with.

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

A subclass's `parametrize` mark applies to the tests it inherits, and passes its values in place of
the fixture the test's body was typed with:

`test_subclass_mark.py`:

```py
import pytest

class TestBase:
    @pytest.fixture
    def x(self) -> int:
        return 1

    # error: [inconsistent-fixture-type] "`test_x` is collected under `test_subclass_mark.py::TestSub`, where `parametrize` passes `x` `Literal["a"]`, but its body was typed with `int`"
    def test_x(self, x) -> None:
        reveal_type(x)  # revealed: int

@pytest.mark.parametrize("x", ["a"])
class TestSub(TestBase): ...
```

An annotated parameter is checked the same way, against its annotation:

`test_annotated.py`:

```py
import pytest

class TestBase:
    @pytest.fixture
    def y(self) -> int:
        return 1

    # error: [inconsistent-fixture-type] "`test_y` is collected under `test_annotated.py::TestStr`, where `y` provides `str`, but its body was typed with `int`"
    def test_y(self, y: int) -> None: ...

class TestStr(TestBase):
    @pytest.fixture
    def y(self) -> str:  # error: [incompatible-method-override]
        return ""
```

A fixture that overrides another and asks for it, then for a fixture that asks for the name in turn,
has pytest give that fixture the overridden one, which it set up last. The module's `db` provides an
`int`, but `helper` is passed the `conftest.py`'s `str`:

`order/conftest.py`:

```py
import pytest

@pytest.fixture
def db() -> str:
    return "conftest"
```

`order/test_order.py`:

```py
import pytest

@pytest.fixture
def helper(db: str) -> str:  # ok
    return db

@pytest.fixture
def db(db, helper) -> int:
    return 1

def test_db(db) -> None:
    reveal_type(db)  # revealed: int
```

## What pytest passes from a source the checker cannot read is reported as unverifiable

Where the value pytest passes a parameter at a test it runs may come from something the checker
cannot read, what the parameter is passed there cannot be checked against the type its body was
typed with. The parameter is reported, naming that source, unless its type is gradual.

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

A module that imports a test and registers fixtures in a loop may give the test any of them there:

`loop/test_loop_a.py`:

```py
import pytest

@pytest.fixture
def impl() -> int:
    return 1

# error: [unverifiable-fixture-type] "`test_x` is collected under `loop/test_loop_b.py`, where `loop/test_loop_b.py` may hold a fixture `impl` the checker does not read, so `impl` cannot be verified against `int`, the type its body was typed with"
def test_x(impl) -> None:
    reveal_type(impl)  # revealed: int
```

`loop/test_loop_b.py`:

```py
import pytest
from test_loop_a import test_x

for name in ["impl"]:
    globals()[name] = pytest.fixture(lambda: "s", name=name)
```

A `pytest_generate_tests` hook that parametrizes a name it computes may parametrize any name:

`hook/conftest.py`:

```py
def pytest_generate_tests(metafunc):
    name = "d" + "b"
    if name in metafunc.fixturenames:
        metafunc.parametrize(name, ["s"])
```

`hook/test_hook.py`:

```py
import pytest

@pytest.fixture
def db() -> int:
    return 1

# error: [unverifiable-fixture-type] "`test_db` is collected under `hook/test_hook.py`, where a `pytest_generate_tests` hook of `hook/conftest.py` may parametrize `db`, so `db` cannot be verified against `int`, the type its body was typed with"
def test_db(db: int) -> None: ...
```

A parameter of a gradual type takes whatever it is passed, so it is not reported: one the place it
is written in gives no type, as the hook leaves `db` here, and one annotated with a union that holds
`Any`:

`hook/test_gradual.py`:

```py
from typing import Any
import pytest

@pytest.fixture
def db() -> int:
    return 1

def test_unannotated(db) -> None:
    reveal_type(db)  # revealed: db@test_unannotated

def test_any(db: int | Any) -> None: ...  # ok
```

A `mock.patch` of a class patches each test method the class inherits, and adds its mock to the
patches the method's function already carries. That function is the one every class that collects
the test holds, so the parameter after the base's own patch is the subclass's mock under the base
too:

`test_class_patch.py`:

```py
from unittest import mock
import pytest

@pytest.fixture
def fx() -> int:
    return 1

class TestBase:
    @mock.patch("os.getcwd")
    # error: [unverifiable-fixture-type] "`test_it` is collected under `test_class_patch.py::TestBase`, where a `mock.patch` of `TestPatched` may pass `fx` a mock, so `fx` cannot be verified against `int`, the type its body was typed with"
    def test_it(self, getcwd, fx) -> None:
        reveal_type(fx)  # revealed: int

@mock.patch("os.getpid")
class TestPatched(TestBase): ...
```

A `pytest_generate_tests` hook that may add marks to `metafunc.definition`, here by handing it to a
function the checker does not follow, writes to the item's own state, which is outside what is
verified. The values of the marks that are read are checked as they are:

`marks/conftest.py`:

```py
def pytest_generate_tests(metafunc):
    configure(metafunc.definition)

def configure(definition): ...
```

`marks/test_marks.py`:

```py
import pytest

@pytest.mark.parametrize("x", [1, 2])
def test_p(x: int) -> None: ...  # ok
```

## A hook that calls the test in pytest's place may pass it anything

A `pytest_pyfunc_call` hook of a `conftest.py` or a plugin that is not a wrapper calls the test in
place of pytest's own, with whatever arguments it gives it, so what each parameter of the test is
passed cannot be verified. The fixtures are still set up as pytest sets them up. A wrapper runs
around pytest's own call, which passes the test what pytest set up:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from pluggy import HookimplMarker
from _pytest.fixtures import fixture as fixture

hookimpl: HookimplMarker
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

class HookimplMarker:
    @overload
    def __call__(self, function: F, *, wrapper: bool = False, hookwrapper: bool = False) -> F: ...
    @overload
    def __call__(self, function: None = None, *, wrapper: bool = False, hookwrapper: bool = False) -> Callable[[F], F]: ...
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
def db() -> int:
    return 1

@pytest.fixture
def client(db: int) -> int:  # ok
    return db
```

`calls/conftest.py`:

```py
def pytest_pyfunc_call(pyfuncitem):
    pyfuncitem.obj(db="from the hook", client="from the hook")
    return True
```

`calls/test_calls.py`:

```py
# error: [unverifiable-fixture-type] "`test_db` is collected under `calls/test_calls.py`, where a `pytest_pyfunc_call` hook of `calls/conftest.py` calls the test in pytest's place, and may pass `db` any value, so `db` cannot be verified against `int`, the type its body was typed with"
# error: [unverifiable-fixture-type] "where a `pytest_pyfunc_call` hook of `calls/conftest.py` calls the test in pytest's place, and may pass `client` any value"
def test_db(db: int, client: int) -> None: ...
```

`wraps/conftest.py`:

```py
import pytest

@pytest.hookimpl(wrapper=True)
def pytest_pyfunc_call(pyfuncitem):
    return (yield)
```

`wraps/test_wraps.py`:

```py
def test_db(db: int) -> None: ...  # ok
```

## An unannotated parameter of a test collected away from its home can be reported

A function that is a test only where pytest collects it away from where it is written, under a test
class inheriting it or in a test module importing it, is typed where it is written, where it is no
test. An unannotated parameter is given no fixture's type there, so its body takes whatever pytest
passes it, and nothing it does with the value is checked. The `untyped-fixture-request` rule, which
is off by default, reports such a parameter and names the type pytest passes it:

```toml
[environment]
python = "/.venv"

[rules]
untyped-fixture-request = "warn"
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
from typing import Any, Callable

class FixtureFunctionDefinition: ...

def fixture(function: Callable[..., Any]) -> FixtureFunctionDefinition: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`shared.py`:

```py
class SharedTests:
    # snapshot: untyped-fixture-request
    def test_roundtrip(self, backend) -> None:
        reveal_type(backend)  # revealed: backend@test_roundtrip

    def test_annotated(self, backend: str) -> None: ...  # ok

# error: [untyped-fixture-request] "`test_helper` is not known to be a test where it is written, so `backend` is not typed with what pytest passes it"
def test_helper(backend) -> None: ...
```

```snapshot
warning[untyped-fixture-request]: `test_roundtrip` is not known to be a test where it is written, so `backend` is not typed with what pytest passes it
 --> src/shared.py:3:30
  |
3 |     def test_roundtrip(self, backend) -> None:
  |                              ^^^^^^^
  |
 ::: src/test_memory.py:9:7
  |
9 | class TestMemory(SharedTests):
  |       ---------- pytest collects the test under `test_memory.py::TestMemory` through this name
info: annotate `backend` with `str`, what pytest passes it, to check the body against it
```

`test_memory.py`:

```py
import pytest

from shared import *

@pytest.fixture
def backend() -> bytes:
    return b"memory"

class TestMemory(SharedTests):
    @pytest.fixture
    def backend(self) -> str:
        return "memory"
```

A type is named only where every test pytest collects is passed one. Where no fixture answers the
name, pytest fails the test and passes it nothing, so no type is named:

`partial.py`:

```py
class PartialTests:
    # snapshot: untyped-fixture-request
    # error: [unknown-fixture] "No fixture named `store` is defined for the test collected under `test_partial.py::TestWithoutStore`"
    def test_store(self, store) -> None: ...
```

```snapshot
warning[untyped-fixture-request]: `test_store` is not known to be a test where it is written, so `store` is not typed with what pytest passes it
 --> src/partial.py:4:26
  |
4 |     def test_store(self, store) -> None: ...
  |                          ^^^^^
  |
 ::: src/test_partial.py:5:7
  |
5 | class TestWithStore(PartialTests):
  |       ------------- pytest collects the test under `test_partial.py::TestWithStore` through this name
info: annotate `store` with a type every value pytest may pass it has, to check the body against it
```

`test_partial.py`:

```py
import pytest

from partial import PartialTests

class TestWithStore(PartialTests):
    @pytest.fixture
    def store(self) -> str:
        return "memory"

class TestWithoutStore(PartialTests): ...
```

A test at its home is typed with the fixtures there, so the rule leaves it alone:

`test_home.py`:

```py
import pytest

@pytest.fixture
def backend() -> str:
    return "memory"

def test_home(backend) -> None:
    reveal_type(backend)  # revealed: str
```

## A fixture method's override provides what the fixture it overrides provides

pytest never calls a fixture method through the attribute: it calls the fixture of the name nearest
the test, passing each parameter by its name. A test written against a base class's fixture is
passed what an override in a test class provides, so the override check compares what the two
fixtures provide, and only that. A parameter the override adds is passed by pytest. An override
under another fixture name takes the place of the base's fixture in the class, and its value is not
compared.

### Where `fixture` returns a fixture definition

From pytest 8.4, `fixture` returns a `FixtureFunctionDefinition`, which every fixture method has as
its type:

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

`test_override.py`:

```py
import pytest

class Database: ...
class Replica(Database): ...
class Other: ...

@pytest.fixture
def url() -> str:
    return ""

class Base:
    @pytest.fixture
    def db(self) -> Database:
        return Database()

class TestOther(Base):
    @pytest.fixture
    # snapshot: incompatible-method-override
    def db(self) -> Other:
        return Other()

class TestReplica(Base):
    @pytest.fixture
    def db(self, url) -> Replica:  # ok
        return Replica()

class TestRenamed(Base):
    @pytest.fixture(name="other")
    def db(self) -> Other:  # ok
        return Other()
```

```snapshot
error[incompatible-method-override]: Invalid override of fixture `db`
  --> src/test_override.py:19:9
   |
19 |     def db(self) -> Other:
   |         ^^ Provides `Other`, where `Base.db` provides `Database`
   |
  ::: src/test_override.py:13:9
   |
13 |     def db(self) -> Database:
   |         -- `Base.db` is defined here
info: pytest passes a test that requests `db` under `TestOther` what `TestOther.db` provides, though the test was written against `Base.db`
info: This violates the Liskov Substitution Principle
```

An override that writes no types provides what its own body returns, and its parameters take what
the fixtures of their names provide, not what the fixture it overrides declares:

`test_unannotated.py`:

```py
import pytest

class TestCount:
    @pytest.fixture
    def count(self):
        return 1

    @pytest.fixture
    def doubled(self, count: int) -> int:
        return count * 2

    # error: [inconsistent-fixture-type] "`test_count` is collected under `test_unannotated.py::TestText`, where `count` provides `str`, but its body was typed with `int`"
    def test_count(self, count) -> None:
        reveal_type(count)  # revealed: int

class TestText(TestCount):
    @pytest.fixture
    def count(self):  # error: [incompatible-method-override] "Provides `str`, where `TestCount.count` provides `int`"
        return "one"

    @pytest.fixture
    def doubled(self, count):  # error: [incompatible-method-override] "Provides `str`, where `TestCount.doubled` provides `int`"
        reveal_type(count)  # revealed: str
        return count * 2
```

pytest calls the function a `staticmethod` or `classmethod` below the fixture decorator holds,
through the descriptor, so such a fixture provides what its function returns, and an override of it
is compared by that:

`test_descriptors.py`:

```py
import pytest

class TestHeld:
    @pytest.fixture
    @staticmethod
    def static_value() -> int:
        return 1

    @pytest.fixture
    @classmethod
    def class_value(cls) -> int:
        return 1

    # error: [inconsistent-fixture-type] "`test_values` is collected under `test_descriptors.py::TestHeldStr`, where `static_value` provides `str`, but its body was typed with `int`"
    def test_values(self, static_value, class_value) -> None:
        reveal_type(static_value)  # revealed: int
        reveal_type(class_value)  # revealed: int

class TestHeldStr(TestHeld):
    @pytest.fixture
    @staticmethod
    def static_value() -> str:  # error: [incompatible-method-override] "Invalid override of fixture `static_value`"
        return "one"
```

`typing.override`, `typing.final` and `abc.abstractmethod` give back what they are given, a function
or the fixture made of it, so pytest finds the fixture and calls its function on whichever side of
the fixture decorator they are:

`test_marked.py`:

```py
import abc
from typing import final

import pytest
import typing_extensions
from typing_extensions import override

class TestBase:
    @pytest.fixture
    def value(self) -> int:
        return 1

class TestBelow(TestBase):
    @pytest.fixture
    @override
    def value(self) -> str:  # error: [incompatible-method-override] "Invalid override of fixture `value`"
        return "one"

class TestAbove(TestBase):
    @override
    @pytest.fixture(scope="function")
    def value(self) -> str:  # error: [incompatible-method-override] "Invalid override of fixture `value`"
        return "one"

class TestBoth(TestBase):
    @typing_extensions.override
    @pytest.fixture
    @final
    def value(self) -> str:  # error: [incompatible-method-override] "Invalid override of fixture `value`"
        return "one"

    def test_value(self, value) -> None:
        reveal_type(value)  # revealed: str

class TestHeld(TestBase):
    @pytest.fixture
    @override
    @staticmethod
    def value() -> str:  # error: [incompatible-method-override] "Invalid override of fixture `value`"
        return "one"

class Abstract(abc.ABC):
    @abc.abstractmethod
    @pytest.fixture
    def value(self) -> int: ...

class TestConcrete(Abstract):
    @override
    @pytest.fixture
    def value(self) -> int:  # ok
        return 1

    # error: [invalid-fixture-type] "Fixture `value` provides `int`, but the parameter is annotated `str`"
    def test_value(self, value: str) -> None: ...
```

What pytest finds under a decorator that may give back something else is not known:

`test_other.py`:

```py
import pytest

def replaced(function: object) -> object:
    return pytest.fixture(lambda: "one")

class TestReplaced:
    @replaced
    @pytest.fixture
    def value(self) -> int:
        return 1

    # error: [unverifiable-fixture-type] "`TestReplaced` may hold a fixture `value` the checker does not read"
    def test_value(self, value: str) -> None: ...
```

A `.by` modifier is written as one of these decorators:

`test_modifiers.by`:

```by
import pytest

class TestBase:
    @pytest.fixture
    def value(self) -> int:
        return 1

class TestModified(TestBase):
    @pytest.fixture
    override def value(self) -> str:  # error: [incompatible-method-override] "Invalid override of fixture `value`"
        return "one"
```

### Where `fixture` returns the function

Before pytest 8.4, `fixture` returns the function it is given, which the override check compares
with the function it overrides as a method. The values provided are compared in its place, as pytest
reads them, so a parameter the override adds is not reported:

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
from typing import Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

@overload
def fixture(function: F, *, scope: str = ..., name: str | None = None) -> F: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> Callable[[F], F]: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`test_override.py`:

```py
import pytest

class Database: ...
class Replica(Database): ...
class Other: ...

@pytest.fixture
def url() -> str:
    return ""

class Base:
    @pytest.fixture
    def db(self) -> Database:
        return Database()

class TestOther(Base):
    @pytest.fixture
    def db(self) -> Other:  # error: [incompatible-method-override] "Invalid override of fixture `db`"
        return Other()

class TestReplica(Base):
    @pytest.fixture
    def db(self, url) -> Replica:  # ok
        return Replica()
```

A method that writes no types usually takes them from the method it overrides. A fixture method
takes none, though `fixture` returns the function, as what pytest passes it and what it provides are
its own: an override that writes no types provides what its body returns, and its parameters take
what the fixtures of their names provide:

`test_unannotated.py`:

```py
import pytest

class TestCount:
    @pytest.fixture
    def count(self):
        return 1

    @pytest.fixture
    def doubled(self, count: int) -> int:
        return count * 2

    # error: [inconsistent-fixture-type] "`test_count` is collected under `test_unannotated.py::TestText`, where `count` provides `str`, but its body was typed with `int`"
    def test_count(self, count) -> None:
        reveal_type(count)  # revealed: int

class TestText(TestCount):
    @pytest.fixture
    def count(self):  # error: [incompatible-method-override] "Provides `str`, where `TestCount.count` provides `int`"
        return "one"

    @pytest.fixture
    def doubled(self, count):  # error: [incompatible-method-override] "Provides `str`, where `TestCount.doubled` provides `int`"
        reveal_type(count)  # revealed: str
        return count * 2
```

pytest calls the function a `staticmethod` or `classmethod` below the fixture decorator holds,
through the descriptor, so such a fixture provides what its function returns, and an override of it
is compared by that:

`test_descriptors.py`:

```py
import pytest

class TestHeld:
    @pytest.fixture
    @staticmethod
    def static_value() -> int:
        return 1

    @pytest.fixture
    @classmethod
    def class_value(cls) -> int:
        return 1

    # error: [inconsistent-fixture-type] "`test_values` is collected under `test_descriptors.py::TestHeldStr`, where `static_value` provides `str`, but its body was typed with `int`"
    def test_values(self, static_value, class_value) -> None:
        reveal_type(static_value)  # revealed: int
        reveal_type(class_value)  # revealed: int

class TestHeldStr(TestHeld):
    @pytest.fixture
    @staticmethod
    def static_value() -> str:  # error: [incompatible-method-override] "Invalid override of fixture `static_value`"
        return "one"
```

`typing.override` gives back what it is given on either side of the fixture decorator:

`test_marked.py`:

```py
import pytest
from typing_extensions import override

class TestBase:
    @pytest.fixture
    def value(self) -> int:
        return 1

class TestBelow(TestBase):
    @pytest.fixture
    @override
    def value(self) -> str:  # error: [incompatible-method-override] "Invalid override of fixture `value`"
        return "one"

class TestAbove(TestBase):
    @override
    @pytest.fixture
    def value(self) -> str:  # error: [incompatible-method-override] "Invalid override of fixture `value`"
        return "one"

    def test_value(self, value) -> None:
        reveal_type(value)  # revealed: str

class TestStatic(TestBase):
    @override
    @staticmethod
    @override
    @pytest.fixture
    def value() -> str:  # error: [incompatible-method-override] "Invalid override of fixture `value`"
        return "one"
```

### A generic base class's fixture provides what its subclass specializes it to

What a fixture of a generic base class provides is read with the type arguments the subclass gives
the base, so an override in `TestInt(Base[int])` is compared with a fixture that provides `int`:

```toml
[environment]
python = "/.venv"
python-version = "3.12"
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
from typing import Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

@overload
def fixture(function: F, *, scope: str = ..., name: str | None = None) -> F: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> Callable[[F], F]: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`test_generic.py`:

```py
from typing import Generic, TypeVar
import pytest

T = TypeVar("T")

class Base(Generic[T]):
    @pytest.fixture
    def value(self) -> T:
        raise NotImplementedError

class TestInt(Base[int]):
    @pytest.fixture
    # error: [incompatible-method-override] "Provides `str`, where `Base.value` provides `int`"
    def value(self) -> str:
        return ""

class TestBool(Base[int]):
    @pytest.fixture
    def value(self) -> bool:  # ok
        return True

class Pep695Base[U]:
    @pytest.fixture
    def value(self) -> list[U]:
        raise NotImplementedError

class TestList(Pep695Base[bool]):
    @pytest.fixture
    # error: [incompatible-method-override] "Provides `list[str]`, where `Pep695Base.value` provides `list[bool]`"
    def value(self) -> list[str]:
        return []

class TestSameList(Pep695Base[bool]):
    @pytest.fixture
    def value(self) -> list[bool]:  # ok
        return []
```

## A generic base class's fixture provides what the test's class specializes it to

A fixture method of a generic base class is read with the type arguments that the class a test is
collected under gives the base, through the class's method resolution order. A test written in
`TestInt(Base[int])` is typed with the `int` that `Base.value` provides there, and a test that
`TestInt` inherits is checked against it.

### Where `fixture` returns a fixture definition

```toml
[environment]
python = "/.venv"
python-version = "3.13"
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

A test of the subclass, and a fixture of it, are typed with what the base's fixture provides there:

`test_generic.py`:

```py
import pytest

class Base[T]:
    def make(self) -> T:
        raise NotImplementedError

    @pytest.fixture
    def value(self) -> T:
        return self.make()

class TestInt(Base[int]):
    def make(self) -> int:
        return 1

    def test_untyped(self, value) -> None:
        reveal_type(value)  # revealed: int

    # error: [invalid-fixture-type] "Fixture `value` provides `int`, but the parameter is annotated `str`"
    def test_typed(self, value: str) -> None: ...
    @pytest.fixture
    def doubled(self, value) -> int:
        reveal_type(value)  # revealed: int
        return value * 2
```

An override in the subclass is compared with the base's fixture as the subclass specializes it:

`test_override.py`:

```py
import pytest

class Base[T]:
    @pytest.fixture
    def value(self) -> T:
        raise NotImplementedError

class TestOverride(Base[int]):
    @pytest.fixture
    # error: [incompatible-method-override] "Provides `str`, where `Base.value` provides `int`"
    def value(self) -> str:
        return ""

class TestNarrower(Base[int]):
    @pytest.fixture
    def value(self) -> bool:  # ok
        return True
```

The type arguments are read through each class in between, as the method resolution order
specializes it, so `Flip[int, str]` gives `Base` its second type argument. A class in between that
declares the fixture again provides it with its own type arguments:

`test_between.py`:

```py
import pytest

class Base[T]:
    @pytest.fixture
    def value(self) -> T:
        raise NotImplementedError

class Flip[A, B](Base[B]): ...

class TestFlip(Flip[int, str]):
    def test_flip(self, value) -> None:
        reveal_type(value)  # revealed: str

class Again[T](Base[T]):
    @pytest.fixture
    def value(self) -> T:
        raise NotImplementedError

class TestAgain(Again[bytes]):
    def test_again(self, value) -> None:
        reveal_type(value)  # revealed: bytes
```

A generator fixture provides what it yields, specialized the same way:

`test_yielding.py`:

```py
from collections.abc import Iterator
import pytest

class Base[T]:
    item: T

    @pytest.fixture
    def value(self) -> Iterator[T]:
        yield self.item

class TestStr(Base[str]):
    def test_yielded(self, value) -> None:
        reveal_type(value)  # revealed: str
```

A base the subclass does not specialize has its type variables' defaults, and a type variable
without one leaves the parameter unknown:

`test_unspecialized.py`:

```py
import pytest

class Defaulted[T = int]:
    @pytest.fixture
    def value(self) -> T:
        raise NotImplementedError

class TestDefaulted(Defaulted):
    def test_default(self, value) -> None:
        reveal_type(value)  # revealed: int

class Base[T]:
    @pytest.fixture
    def other(self) -> T:
        raise NotImplementedError

class TestRaw(Base):  # error: [missing-type-argument]
    def test_raw(self, other) -> None:
        reveal_type(other)  # revealed: other@test_raw
```

A generic class's own tests and fixtures see its type variables rather than their defaults, since a
subclass may give the class another type argument:

`test_own_default.py`:

```py
import pytest

class Shared[T = int]:
    @pytest.fixture
    def value(self) -> T:
        raise NotImplementedError

    def test_shared(self, value) -> None:
        reveal_type(value)  # revealed: value@test_shared

    @pytest.fixture
    def derived(self, value) -> list[T]:
        return [value]

class TestStr(Shared[str]):
    def test_derived(self, derived) -> None:
        reveal_type(derived)  # revealed: list[str]
```

A test that a base class writes is checked under each subclass that collects it, with the type
arguments that subclass gives:

`test_shared.py`:

```py
import pytest

class Shared[T]:
    @pytest.fixture
    def value(self) -> T:
        raise NotImplementedError

    # error: [inconsistent-fixture-type] "`test_shared` is collected under `test_shared.py::TestStr`, where `value` provides `str`, but its body was typed with `int`"
    def test_shared(self, value: int) -> None: ...

class TestInt(Shared[int]): ...
class TestStr(Shared[str]): ...
```

`Generic[T]` declares the same:

`test_legacy.py`:

```py
from typing import Generic, TypeVar
import pytest

T = TypeVar("T")

class Base(Generic[T]):
    @pytest.fixture
    def value(self) -> T:
        raise NotImplementedError

class TestInt(Base[int]):
    def test_untyped(self, value) -> None:
        reveal_type(value)  # revealed: int

    # error: [invalid-fixture-type] "Fixture `value` provides `int`, but the parameter is annotated `str`"
    def test_typed(self, value: str) -> None: ...
```

### Where `fixture` returns the function

```toml
[environment]
python = "/.venv"
python-version = "3.12"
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
from typing import Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

@overload
def fixture(function: F, *, scope: str = ..., name: str | None = None) -> F: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> Callable[[F], F]: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
```

`test_generic.py`:

```py
import pytest

class Base[T]:
    @pytest.fixture
    def value(self) -> T:
        raise NotImplementedError

    # error: [inconsistent-fixture-type] "`test_shared` is collected under `test_generic.py::TestStr`, where `value` provides `str`, but its body was typed with `int`"
    def test_shared(self, value: int) -> None: ...

class TestInt(Base[int]):
    def test_untyped(self, value) -> None:
        reveal_type(value)  # revealed: int

    # error: [invalid-fixture-type] "Fixture `value` provides `int`, but the parameter is annotated `str`"
    def test_typed(self, value: str) -> None: ...

class TestStr(Base[str]): ...
```

### An asynchronous fixture provides what a plugin awaits, specialized

```toml
[environment]
python = "/.venv"
python-version = "3.12"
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

`test_async.py`:

```py
from collections.abc import AsyncIterator
import pytest

class Base[T]:
    item: T

    @pytest.fixture
    async def returned(self) -> T:
        return self.item

    @pytest.fixture
    async def yielded(self) -> AsyncIterator[T]:
        yield self.item

class TestInt(Base[int]):
    def test_it(self, returned, yielded) -> None:
        reveal_type(returned)  # revealed: int
        reveal_type(yielded)  # revealed: int
```

## A test a hook may name is checked where pytest collects it

pytest collects tests by its `python_files`, `python_classes` and `python_functions` options, which
a hook may add patterns to as pytest runs, through `config.addinivalue_line`. A test only such a
pattern names is not a test where it is written, whose types are read off the configuration files,
so its body is not typed with fixtures. pytest collects it all the same, and what it passes the test
there is checked against the body's type.

### A pattern written as a literal

A literal pattern collects what it names, as the configuration's own patterns do:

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
from typing import Any, Callable

class FixtureFunctionDefinition: ...

def fixture(function: Callable[..., Any]) -> FixtureFunctionDefinition: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class Config:
    option: argparse.Namespace
    inicfg: dict[str, Any]
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/main.pyi`:

```pyi
from _pytest.config import Config

class Session:
    config: Config
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config
from _pytest.main import Session

def pytest_configure(config: Config) -> None: ...
def pytest_sessionstart(session: Session) -> None: ...
def pytest_load_initial_conftests(early_config: Config) -> None: ...
def pytest_assertrepr_compare(config: Config, op: str, left: object, right: object) -> list[str] | None: ...
```

`conftest.py`:

```py
import pytest
from _pytest.config import Config

def pytest_configure(config):
    config.addinivalue_line("python_functions", "check_")
    config.addinivalue_line("python_classes", "Suite")
    config.addinivalue_line("python_files", "check_*.py")
    # the method called unbound, on the configuration's class
    Config.addinivalue_line(config, "python_functions", "verify_")

@pytest.fixture
def db():
    return "x"
```

`test_named.py`:

```py
# error: [inconsistent-fixture-type] "`check_db` is collected under `test_named.py`, where `db` provides `str`, but its body was typed with `int`"
def check_db(db: int) -> None: ...
def check_str(db: str) -> None: ...  # ok
def check_untyped(db) -> None:
    reveal_type(db)  # revealed: db@check_untyped

# error: [inconsistent-fixture-type] "`verify_db` is collected under `test_named.py`, where `db` provides `str`"
def verify_db(db: int) -> None: ...

class SuiteOfChecks:
    # error: [inconsistent-fixture-type] "`test_method` is collected under `test_named.py::SuiteOfChecks`, where `db` provides `str`"
    def test_method(self, db: int) -> None: ...

def helper(db: int) -> None: ...  # ok
```

`check_module.py`:

```py
# error: [inconsistent-fixture-type] "`test_in_module` is collected under `check_module.py`, where `db` provides `str`"
def test_in_module(db: int) -> None: ...
```

`helpers.py`:

```py
def test_helper(db: int) -> None: ...  # ok
```

### A pattern that is one of several literals

An argument whose type is a union of literals is one of them in each run, which may be any, so the
call adds none of them, and is reported. A `for` over a display of literals passes each of them in
turn, so a call in its body adds a pattern for each value the loop's name is bound to there, and one
in the bodies of two such loops a pattern for each combination of their values:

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
from typing import Any, Callable

class FixtureFunctionDefinition: ...

def fixture(function: Callable[..., Any]) -> FixtureFunctionDefinition: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class Config:
    option: argparse.Namespace
    inicfg: dict[str, Any]
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/main.pyi`:

```pyi
from _pytest.config import Config

class Session:
    config: Config
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config
from _pytest.main import Session

def pytest_configure(config: Config) -> None: ...
def pytest_sessionstart(session: Session) -> None: ...
def pytest_load_initial_conftests(early_config: Config) -> None: ...
def pytest_assertrepr_compare(config: Config, op: str, left: object, right: object) -> list[str] | None: ...
```

`conftest.py`:

```py
from typing import Literal

import pytest

def prefix() -> Literal["check_", "verify_"]:
    return "check_"

def option() -> Literal["python_functions", "markers"]:
    return "markers"

def pytest_configure(config):
    # snapshot: unreadable-naming-pattern
    config.addinivalue_line("python_functions", prefix())
    # error: [unreadable-naming-pattern] "This passes one of several literals, so it adds no pattern"
    config.addinivalue_line(option(), "check_")
    for line in ("each_", "every_"):
        config.addinivalue_line("python_functions", line)
    else:
        # the `else` runs once, with the last value
        # error: [unreadable-naming-pattern] "This passes one of several literals, so it adds no pattern"
        config.addinivalue_line("python_functions", line)
    # error: [unreadable-naming-pattern] "This passes one of several literals, so it adds no pattern"
    config.addinivalue_line("python_functions", line)
    for name in ("python_functions", "python_classes"):
        for line in ("Both", "both_"):
            config.addinivalue_line(name, line)

@pytest.fixture
def db():
    return "x"
```

```snapshot
warning[unreadable-naming-pattern]: This passes one of several literals, so it adds no pattern
  --> src/conftest.py:13:5
   |
13 |     config.addinivalue_line("python_functions", prefix())
   |     ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
info: a run passes one of the literals an argument's type may be; only a `for` over a display of literals passes each of them
```

`test_union.py`:

```py
def check_db(db: int) -> None: ...  # ok
def verify_db(db: int) -> None: ...  # ok

# error: [inconsistent-fixture-type] "`each_db` is collected under `test_union.py`, where `db` provides `str`"
def each_db(db: int) -> None: ...

# error: [inconsistent-fixture-type] "`every_db` is collected under `test_union.py`, where `db` provides `str`"
def every_db(db: int) -> None: ...

# error: [inconsistent-fixture-type] "`both_db` is collected under `test_union.py`, where `db` provides `str`"
def both_db(db: int) -> None: ...

class BothChecks:
    # error: [inconsistent-fixture-type] "`test_method` is collected under `test_union.py::BothChecks`, where `db` provides `str`"
    def test_method(self, db: int) -> None: ...
```

### A pattern names what pytest collects once it is added

pytest collects a module, class or function by the patterns it has by then. It loads the
`conftest.py` of a directory before it collects anything in that directory, so a pattern that
conftest adds names what is in its directory and below. A module elsewhere may be collected before
the conftest is loaded, as `a/` is before `b/` in a run of both, and its functions are not taken to
be tests for that pattern:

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
from typing import Any, Callable

class FixtureFunctionDefinition: ...

def fixture(function: Callable[..., Any]) -> FixtureFunctionDefinition: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class Config:
    option: argparse.Namespace
    inicfg: dict[str, Any]
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/main.pyi`:

```pyi
from _pytest.config import Config

class Session:
    config: Config
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config
from _pytest.main import Session

def pytest_configure(config: Config) -> None: ...
def pytest_sessionstart(session: Session) -> None: ...
def pytest_load_initial_conftests(early_config: Config) -> None: ...
def pytest_assertrepr_compare(config: Config, op: str, left: object, right: object) -> list[str] | None: ...
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def db():
    return "x"
```

`b/conftest.py`:

```py
def pytest_configure(config):
    config.addinivalue_line("python_functions", "check_")
```

`b/test_b.py`:

```py
# error: [inconsistent-fixture-type] "`check_late` is collected under `b/test_b.py`, where `db` provides `str`, but its body was typed with `int`"
def check_late(db: int) -> None: ...
```

`a/test_a.py`:

```py
def check_early(db: int) -> None: ...  # ok
```

### A pattern that is not read is reported where it is written

A pattern that is not a literal, the list `config.getini` returns for a naming option, which any
pattern may be added to, either method read other than to call it, or a hook that cannot be read,
adds nothing. Each such write is reported once, where it is written, and no function or class is
taken to be a test for it:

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
from typing import Any, Callable

class FixtureFunctionDefinition: ...

def fixture(function: Callable[..., Any]) -> FixtureFunctionDefinition: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class Config:
    option: argparse.Namespace
    inicfg: dict[str, Any]
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/main.pyi`:

```pyi
from _pytest.config import Config

class Session:
    config: Config
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config
from _pytest.main import Session

def pytest_configure(config: Config) -> None: ...
def pytest_sessionstart(session: Session) -> None: ...
def pytest_load_initial_conftests(early_config: Config) -> None: ...
def pytest_assertrepr_compare(config: Config, op: str, left: object, right: object) -> list[str] | None: ...
```

`conftest.py`:

```py
import os

import pytest

def pytest_configure(config):
    # snapshot: unreadable-naming-pattern
    config.addinivalue_line("python_functions", os.environ["PREFIX"])
    # error: [unreadable-naming-pattern] "This may add a pattern to a naming option, which is not read"
    config.addinivalue_line(os.environ["OPTION"], "check_")
    # error: [unreadable-naming-pattern] "A method that adds to the naming options is read other than to call it"
    add = config.addinivalue_line
    add("python_functions", "check_")
    # error: [unreadable-naming-pattern] "The `python_classes` patterns this returns may be added to"
    config.getini("python_classes").append(os.environ["CLASSES"])
    # error: [unreadable-naming-pattern] "This use of the configuration may change the naming options"
    config.inicfg["python_functions"] = "verify_"

def make_hook():
    def hook(parser) -> None: ...
    return hook

# error: [unreadable-naming-pattern] "This hook is not read, and may add patterns to the naming options"
pytest_addoption = make_hook()

@pytest.fixture
def db():
    return "x"
```

```snapshot
warning[unreadable-naming-pattern]: The pattern this adds to `python_functions` is not read
 --> src/conftest.py:7:5
  |
7 |     config.addinivalue_line("python_functions", os.environ["PREFIX"])
  |     ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
info: pytest may collect tests by such a pattern, and what it passes them is not checked
```

`test_unread.py`:

```py
def check_db(db: int) -> None: ...  # ok
def helper(db: int) -> None: ...  # ok
def other(missing: int) -> None: ...  # ok

class Checks:
    def method(self, db: int) -> None: ...  # ok
```

### A hook pytest may call after it collects adds nothing

pytest calls the hooks a plugin declares historic, such as `pytest_configure`, as it registers the
plugin, before it collects any test the plugin sees. It may call another hook only after it has
collected the tests, as it does `pytest_sessionfinish`, or never, as it does the
`pytest_load_initial_conftests` of a `conftest.py`. A pattern such a hook adds names no test, and
the write is reported where it is made:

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
from typing import Any, Callable

class FixtureFunctionDefinition: ...

def fixture(function: Callable[..., Any]) -> FixtureFunctionDefinition: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class Config:
    option: argparse.Namespace
    inicfg: dict[str, Any]
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/main.pyi`:

```pyi
from _pytest.config import Config

class Session:
    config: Config
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config
from _pytest.main import Session

def pytest_configure(config: Config) -> None: ...
def pytest_sessionstart(session: Session) -> None: ...
def pytest_sessionfinish(session: Session) -> None: ...
def pytest_load_initial_conftests(early_config: Config) -> None: ...
def pytest_assertrepr_compare(config: Config, op: str, left: object, right: object) -> list[str] | None: ...
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def db():
    return "x"

def pytest_sessionfinish(session):
    # error: [unreadable-naming-pattern] "pytest may not call `pytest_sessionfinish` before it collects, so this adds no pattern"
    session.config.addinivalue_line("python_functions", "late_")

def pytest_load_initial_conftests(early_config):
    # error: [unreadable-naming-pattern] "pytest may not call `pytest_load_initial_conftests` before it collects, so this adds no pattern"
    early_config.addinivalue_line("python_functions", "early_")
```

A test module is not a plugin, so pytest calls none of its hooks:

`test_hooks.py`:

```py
def pytest_configure(config):
    config.addinivalue_line("python_functions", "check_")

def check_db(db: int) -> None: ...  # ok
def late_db(db: int) -> None: ...  # ok
def early_db(db: int) -> None: ...  # ok
```

### A pattern added on only some ways through a hook adds nothing

A hook adds a pattern only where it makes the call each time it runs. A call inside a branch of an
`if`, a loop, the body of a `try` or a `with`, or an operand a boolean operation may not evaluate,
or one a `return` before it may skip, adds its pattern in some runs alone, and names no test. Nor
does one in a generator, a call of which runs none of its body. Each is reported where it is made. A
`for` over a display of values runs its body once for each of them, so a call in it adds a pattern
for each value, unless a `break`, a `continue` or a `return` may end the loop early:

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
from typing import Any, Callable

class FixtureFunctionDefinition: ...

def fixture(function: Callable[..., Any]) -> FixtureFunctionDefinition: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class Config:
    option: argparse.Namespace
    inicfg: dict[str, Any]
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/main.pyi`:

```pyi
from _pytest.config import Config

class Session:
    config: Config
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config
from _pytest.main import Session

def pytest_configure(config: Config) -> None: ...
def pytest_sessionstart(session: Session) -> None: ...
def pytest_load_initial_conftests(early_config: Config) -> None: ...
def pytest_assertrepr_compare(config: Config, op: str, left: object, right: object) -> list[str] | None: ...
```

`conftest.py`:

```py
import os

import pytest

@pytest.fixture
def db():
    return "x"

def add_checks(config):
    config.addinivalue_line("python_functions", "check_")

def add_lazily(config):
    # error: [unreadable-naming-pattern] "This may not run each time the hook does, so it adds no pattern"
    config.addinivalue_line("python_functions", "lazy_")
    yield

def pytest_configure(config):
    config.addinivalue_line("python_functions", "first_")
    if "CHECKS" in os.environ:
        # snapshot: unreadable-naming-pattern
        config.addinivalue_line("python_functions", "branch_")
    # error: [unreadable-naming-pattern] "This may not run each time the hook does, so it adds no pattern"
    "CHECKS" in os.environ and add_checks(config)
    for _ in range(1):
        # error: [unreadable-naming-pattern] "This may not run each time the hook does, so it adds no pattern"
        config.addinivalue_line("python_functions", "loop_")
    for prefix in ("each_", "every_"):
        config.addinivalue_line("python_functions", prefix)
    for prefix in ("once_", "twice_"):
        # error: [unreadable-naming-pattern] "This may not run each time the hook does, so it adds no pattern"
        config.addinivalue_line("python_functions", prefix)
        break
    try:
        # error: [unreadable-naming-pattern] "This may not run each time the hook does, so it adds no pattern"
        config.addinivalue_line("python_functions", "attempt_")
    finally:
        config.addinivalue_line("python_functions", "final_")
    add_lazily(config)
    if "ALL" not in os.environ:
        return
    # error: [unreadable-naming-pattern] "This may not run each time the hook does, so it adds no pattern"
    config.addinivalue_line("python_functions", "late_")
```

```snapshot
warning[unreadable-naming-pattern]: This may not run each time the hook does, so it adds no pattern
  --> src/conftest.py:21:9
   |
21 |         config.addinivalue_line("python_functions", "branch_")
   |         ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
info: a pattern is added only by a call made on every way through the hook: not by one inside an `if`, a `try`, a `with` or a loop that may not run once for each of its values, after a `return`, or in a generator
```

`test_ways.py`:

```py
# error: [inconsistent-fixture-type] "`first_db` is collected under `test_ways.py`, where `db` provides `str`, but its body was typed with `int`"
def first_db(db: int) -> None: ...

# error: [inconsistent-fixture-type] "`final_db` is collected under `test_ways.py`, where `db` provides `str`, but its body was typed with `int`"
def final_db(db: int) -> None: ...

# error: [inconsistent-fixture-type] "`each_db` is collected under `test_ways.py`, where `db` provides `str`, but its body was typed with `int`"
def each_db(db: int) -> None: ...

# error: [inconsistent-fixture-type] "`every_db` is collected under `test_ways.py`, where `db` provides `str`, but its body was typed with `int`"
def every_db(db: int) -> None: ...
def once_db(db: int) -> None: ...  # ok
def twice_db(db: int) -> None: ...  # ok
def branch_db(db: int) -> None: ...  # ok
def check_db(db: int) -> None: ...  # ok
def loop_db(db: int) -> None: ...  # ok
def attempt_db(db: int) -> None: ...  # ok
def lazy_db(db: int) -> None: ...  # ok
def late_db(db: int) -> None: ...  # ok
```

### A pattern is added only through the configuration

A call of `addinivalue_line` adds a pattern only where it is called on the configuration: a value
whose type is pytest's `Config`, as a hook's `config` is, or a parameter of a function every call it
is read from passes the configuration to, as `add_verifies(config)` does. A value whose type the
checker cannot see into may be anything with such a method, so a call on it adds nothing, and is
reported. A call one caller makes on the configuration adds its pattern, whatever another caller
passes:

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
from typing import Any, Callable

class FixtureFunctionDefinition: ...

def fixture(function: Callable[..., Any]) -> FixtureFunctionDefinition: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class Config:
    option: argparse.Namespace
    inicfg: dict[str, Any]
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/main.pyi`:

```pyi
from _pytest.config import Config

class Session:
    config: Config
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config
from _pytest.main import Session

def pytest_configure(config: Config) -> None: ...
def pytest_sessionstart(session: Session) -> None: ...
def pytest_load_initial_conftests(early_config: Config) -> None: ...
def pytest_assertrepr_compare(config: Config, op: str, left: object, right: object) -> list[str] | None: ...
```

`conftest.py`:

```py
from typing import Any

import pytest

@pytest.fixture
def db():
    return "x"

class Recorder:
    def addinivalue_line(self, name: str, line: str) -> None: ...

def add_verifies(c):
    c.addinivalue_line("python_functions", "verify_")

def add_checks(c):
    # snapshot: unreadable-naming-pattern
    c.addinivalue_line("python_functions", "check_")

def add_probes(c):
    c.addinivalue_line("python_functions", "probe_")

def add_nested(config):
    def nested():
        # error: [unreadable-naming-pattern] "This may not be called on the configuration, so it adds no pattern"
        config.addinivalue_line("python_functions", "nested_")
    config = Recorder()
    nested()

def pytest_configure(config):
    recorder: Any = Recorder()
    # error: [unreadable-naming-pattern] "This may not be called on the configuration, so it adds no pattern"
    recorder.addinivalue_line("python_functions", "any_")
    add_verifies(config)
    add_verifies(c=config)
    add_checks(Recorder())
    add_probes(Recorder())
    add_probes(config)
    add_nested(config)
```

```snapshot
warning[unreadable-naming-pattern]: This may not be called on the configuration, so it adds no pattern
  --> src/conftest.py:17:5
   |
17 |     c.addinivalue_line("python_functions", "check_")
   |     ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
info: a pattern is added only through what is the configuration: a value whose type is pytest's `Config`, or a parameter every call passes it to
```

`test_receivers.py`:

```py
# error: [inconsistent-fixture-type] "`verify_db` is collected under `test_receivers.py`, where `db` provides `str`"
def verify_db(db: int) -> None: ...

# error: [inconsistent-fixture-type] "`probe_db` is collected under `test_receivers.py`, where `db` provides `str`"
def probe_db(db: int) -> None: ...
def check_db(db: int) -> None: ...  # ok
def any_db(db: int) -> None: ...  # ok
def nested_db(db: int) -> None: ...  # ok
```

### A write one plugin reads is still reported where another's is not read

A function two plugins call adds its pattern only where the plugin whose call is read is registered.
Here the `conftest.py` of `a/` passes `helper` the configuration, so `check_` names the tests of
`a/`, but those of `b/` reach it through a value typed `Any` and through a hook pytest is not known
to call before it collects. Neither adds the pattern for `b/`, so the write is reported:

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
from typing import Any, Callable

class FixtureFunctionDefinition: ...

def fixture(function: Callable[..., Any]) -> FixtureFunctionDefinition: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class Config:
    option: argparse.Namespace
    inicfg: dict[str, Any]
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/main.pyi`:

```pyi
from _pytest.config import Config

class Session:
    config: Config
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config
from _pytest.main import Session

def pytest_configure(config: Config) -> None: ...
def pytest_sessionstart(session: Session) -> None: ...
def pytest_load_initial_conftests(early_config: Config) -> None: ...
def pytest_assertrepr_compare(config: Config, op: str, left: object, right: object) -> list[str] | None: ...
```

`helpers.py`:

```py
def helper(c):
    # error: [unreadable-naming-pattern] "This may not be called on the configuration, so it adds no pattern"
    c.addinivalue_line("python_functions", "check_")

def late(c):
    # error: [unreadable-naming-pattern] "pytest may not call `pytest_sessionstart` before it collects, so this adds no pattern"
    c.addinivalue_line("python_functions", "verify_")
```

`a/conftest.py`:

```py
import pytest

from helpers import helper, late

@pytest.fixture
def db():
    return "x"

def pytest_configure(config):
    helper(config)
    late(config)
```

`a/test_a.py`:

```py
# error: [inconsistent-fixture-type] "`check_a` is collected under `a/test_a.py`, where `db` provides `str`"
def check_a(db: int) -> None: ...

# error: [inconsistent-fixture-type] "`verify_a` is collected under `a/test_a.py`, where `db` provides `str`"
def verify_a(db: int) -> None: ...
```

`b/conftest.py`:

```py
from typing import Any, cast

import pytest

from helpers import helper, late

@pytest.fixture
def db():
    return "x"

def pytest_configure(config):
    helper(cast(Any, config))

def pytest_sessionstart(session):
    late(session.config)
```

`b/test_b.py`:

```py
def check_b(db: int) -> None: ...  # ok
def verify_b(db: int) -> None: ...  # ok
```

### A hook bound where it may not run adds nothing

pytest reads a hook from what its module holds once it is imported. A hook adds patterns only where
the module binds its name once and for all: by a statement at the top of the module, outside any
`if`, `try`, loop or `with`, with nothing binding or deleting the name after it. A hook bound in a
branch, as under `if TYPE_CHECKING:` or a check of the platform, which a run may not take whatever
the checker takes it to be, adds nothing, and is reported where it is bound:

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
from typing import Any, Callable

class FixtureFunctionDefinition: ...

def fixture(function: Callable[..., Any]) -> FixtureFunctionDefinition: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class Config:
    option: argparse.Namespace
    inicfg: dict[str, Any]
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/main.pyi`:

```pyi
from _pytest.config import Config

class Session:
    config: Config
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config
from _pytest.main import Session

def pytest_configure(config: Config) -> None: ...
def pytest_sessionstart(session: Session) -> None: ...
def pytest_load_initial_conftests(early_config: Config) -> None: ...
def pytest_assertrepr_compare(config: Config, op: str, left: object, right: object) -> list[str] | None: ...
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def db():
    return "x"
```

`platforms/conftest.py`:

```py
import sys

if sys.platform == "win32":
    # snapshot: unreadable-naming-pattern
    def pytest_configure(config):
        config.addinivalue_line("python_functions", "check_")
```

```snapshot
warning[unreadable-naming-pattern]: pytest may not read `pytest_configure` from this binding, so it adds no pattern
 --> src/platforms/conftest.py:5:9
  |
5 |     def pytest_configure(config):
  |         ^^^^^^^^^^^^^^^^
info: a pattern is added only through a name bound once and for all: by a statement at the top of its module, class or function, outside any `if`, `try`, loop or `with`, with nothing binding or deleting the name after it
```

`platforms/test_platforms.py`:

```py
def check_db(db: int) -> None: ...  # ok
```

`checking/conftest.py`:

```py
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    # error: [unreadable-naming-pattern] "pytest may not read `pytest_configure` from this binding, so it adds no pattern"
    def pytest_configure(config):
        config.addinivalue_line("python_functions", "check_")
```

`checking/test_checking.py`:

```py
def check_db(db: int) -> None: ...  # ok
```

`branches/conftest.py`:

```py
import os

if "FAST" in os.environ:
    # error: [unreadable-naming-pattern] "pytest may not read `pytest_configure` from this binding, so it adds no pattern"
    def pytest_configure(config):
        config.addinivalue_line("python_functions", "fast_")

else:
    # error: [unreadable-naming-pattern] "pytest may not read `pytest_configure` from this binding, so it adds no pattern"
    def pytest_configure(config):
        config.addinivalue_line("python_functions", "slow_")
```

`branches/test_branches.py`:

```py
def fast_db(db: int) -> None: ...  # ok
def slow_db(db: int) -> None: ...  # ok
```

`deleted/conftest.py`:

```py
# error: [unreadable-naming-pattern] "pytest may not read `pytest_configure` from this binding, so it adds no pattern"
def pytest_configure(config):
    config.addinivalue_line("python_functions", "check_")

del pytest_configure
```

`deleted/test_deleted.py`:

```py
def check_db(db: int) -> None: ...  # ok
```

A binding at the top of the module that a later one replaces is not what pytest reads, and adds
nothing either, without a report:

`replaced/conftest.py`:

```py
def pytest_configure(config):
    config.addinivalue_line("python_functions", "first_")

def pytest_configure(config):
    config.addinivalue_line("python_functions", "second_")
```

`replaced/test_replaced.py`:

```py
def first_db(db: int) -> None: ...  # ok

# error: [inconsistent-fixture-type] "`second_db` is collected under `replaced/test_replaced.py`, where `db` provides `str`"
def second_db(db: int) -> None: ...
```

`unset/conftest.py`:

```py
def pytest_configure(config):
    config.addinivalue_line("python_functions", "check_")

pytest_configure = None  # error: [invalid-assignment]
```

`unset/test_unset.py`:

```py
def check_db(db: int) -> None: ...  # ok
```

### A function a hook may call another of adds nothing

So with a function a hook calls: its patterns are added only where the name it is called by is bound
to it alone, once and for all. A call whose name a branch or a `try` binds may call another
function, or none, adds nothing, and is reported:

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
from typing import Any, Callable

class FixtureFunctionDefinition: ...

def fixture(function: Callable[..., Any]) -> FixtureFunctionDefinition: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class Config:
    option: argparse.Namespace
    inicfg: dict[str, Any]
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/main.pyi`:

```pyi
from _pytest.config import Config

class Session:
    config: Config
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config
from _pytest.main import Session

def pytest_configure(config: Config) -> None: ...
def pytest_sessionstart(session: Session) -> None: ...
def pytest_load_initial_conftests(early_config: Config) -> None: ...
def pytest_assertrepr_compare(config: Config, op: str, left: object, right: object) -> list[str] | None: ...
```

`conftest.py`:

```py
import os

import pytest

@pytest.fixture
def db():
    return "x"

if "FAST" in os.environ:
    def add_checks(config):
        config.addinivalue_line("python_functions", "fast_")

else:
    def add_checks(config):
        config.addinivalue_line("python_functions", "slow_")

def add_verifies(config):
    pass

if "VERIFY" in os.environ:
    def add_verifies(config):
        config.addinivalue_line("python_functions", "verify_")

try:
    def add_attempts(config):
        config.addinivalue_line("python_functions", "attempt_")

except Exception:
    pass

def add_always(config):
    config.addinivalue_line("python_functions", "always_")

def pytest_configure(config):
    # snapshot: unreadable-naming-pattern
    add_checks(config)
    # error: [unreadable-naming-pattern] "The function called here may be another, so this adds no pattern"
    add_verifies(config)
    # error: [unreadable-naming-pattern] "The function called here may be another, so this adds no pattern"
    add_attempts(config)
    add = add_always
    add(config)
```

```snapshot
warning[unreadable-naming-pattern]: The function called here may be another, so this adds no pattern
  --> src/conftest.py:36:5
   |
36 |     add_checks(config)
   |     ^^^^^^^^^^^^^^^^^^
info: a pattern is added only through a name bound once and for all: by a statement at the top of its module, class or function, outside any `if`, `try`, loop or `with`, with nothing binding or deleting the name after it
```

`test_callees.py`:

```py
def fast_db(db: int) -> None: ...  # ok
def slow_db(db: int) -> None: ...  # ok
def verify_db(db: int) -> None: ...  # ok
def attempt_db(db: int) -> None: ...  # ok

# error: [inconsistent-fixture-type] "`always_db` is collected under `test_callees.py`, where `db` provides `str`"
def always_db(db: int) -> None: ...
```

### A plugin registered on only some runs adds nothing

A plugin's hooks add patterns only where every run registers the plugin: a hook registers it with a
call it makes each time it runs, and a `pytest_plugins` names it that its module binds once and for
all. A plugin registered otherwise adds nothing, and is reported where it is registered:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable

class FixtureFunctionDefinition: ...

def fixture(function: Callable[..., Any]) -> FixtureFunctionDefinition: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from typing import Any

from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    option: argparse.Namespace
    inicfg: dict[str, Any]
    pluginmanager: PytestPluginManager
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
```

`conftest.py`:

```py
import os

import pytest

@pytest.fixture
def db():
    return "x"

class Always:
    def pytest_configure(self, config):
        config.addinivalue_line("python_functions", "always_")

class Checks:
    def pytest_configure(self, config):
        config.addinivalue_line("python_functions", "check_")

class Verifies:
    def pytest_configure(self, config):
        config.addinivalue_line("python_functions", "verify_")

def pytest_configure(config):
    config.pluginmanager.register(Always())
    if "CHECKS" in os.environ:
        # snapshot: unreadable-naming-pattern
        config.pluginmanager.register(Checks())
    if "VERIFY" not in os.environ:
        return
    # error: [unreadable-naming-pattern] "This may not register the plugin on every run, so its hooks add no pattern"
    config.pluginmanager.register(Verifies())

if "EXTRA" in os.environ:
    # error: [unreadable-naming-pattern] "This may not register the plugin on every run, so its hooks add no pattern"
    pytest_plugins = ["extra"]
```

```snapshot
warning[unreadable-naming-pattern]: This may not register the plugin on every run, so its hooks add no pattern
  --> src/conftest.py:25:9
   |
25 |         config.pluginmanager.register(Checks())
   |         ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
info: a plugin's hooks add patterns only where every run registers it: by a call made on every way through a hook, or by a `pytest_plugins` its module binds once and for all
```

`extra.py`:

```py
def pytest_configure(config):
    config.addinivalue_line("python_functions", "extra_")
```

`test_registered.py`:

```py
# error: [inconsistent-fixture-type] "`always_db` is collected under `test_registered.py`, where `db` provides `str`"
def always_db(db: int) -> None: ...
def check_db(db: int) -> None: ...  # ok
def verify_db(db: int) -> None: ...  # ok
def extra_db(db: int) -> None: ...  # ok
```

### Writes that name no test

pytest reads its naming options from the configuration once it is configured, so an `-o` a hook
writes to the options of the command line names nothing. Nor does a list `config.getini` returns
that is only compared with a literal, tested, indexed, formatted, iterated over or handed to a
builtin that only reads it, such as `len`, `sorted`, `print` or a string's `join`, which no code is
handed to add to, nor one of an option that is not a naming option, whichever of several literals it
is, nor `getattr` of a name that is not a literal on a value its type does not make the
configuration. A list a hook pytest calls once it has collected hands to other code may be added to,
but too late to name a test. pytest reads a hook only from a routine, so a module, a class or any
other value whose type is not a routine's, bound to a name of a hook's form, adds nothing either:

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
from typing import Any, Callable

class FixtureFunctionDefinition: ...

def fixture(function: Callable[..., Any]) -> FixtureFunctionDefinition: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class Config:
    option: argparse.Namespace
    inicfg: dict[str, Any]
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/main.pyi`:

```pyi
from _pytest.config import Config

class Session:
    config: Config
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config
from _pytest.main import Session

def pytest_configure(config: Config) -> None: ...
def pytest_sessionstart(session: Session) -> None: ...
def pytest_load_initial_conftests(early_config: Config) -> None: ...
def pytest_assertrepr_compare(config: Config, op: str, left: object, right: object) -> list[str] | None: ...
```

`conftest.py`:

```py
import json as pytest_json
import os
from typing import Literal

import pytest

class pytest_settings:
    pass

pytest_timeout = 5
pytest_args = ("-x",)
pytest_paths = ["tests"]
pytest_options = {"verbose": True}
pytest_environment = os.environ.get("PYTEST_ENVIRONMENT")
pytest_nothing = None

def is_auto(config, name):
    return config.getini(name) == "auto"

def non_naming() -> Literal["markers", "addopts"]:
    return "markers"

def pytest_configure(config):
    config.option.override_ini = ["python_functions=check_"]
    config.addinivalue_line("markers", "slow: a slow test")
    config.getini(non_naming()).append("check_")
    if is_auto(config, "mode") or not config.getini("python_functions"):
        for pattern in config.getini("python_classes"):
            print(pattern)
    print(len(config.getini("python_files")), sorted(config.getini("python_classes")))
    print(", ".join(config.getini("python_functions")))

def pytest_assertrepr_compare(config, op, left, right):
    assert config.getini("python_classes")
    # pytest calls this hook once it has collected, so what it may write adds nothing either way
    patterns = config.getini("python_files")
    header = f"{config.getini('python_functions')} {config.getini('python_files')[0]}"
    for key in config.inicfg:
        print(key, config.inicfg[key])
    return [header, str(getattr(left, op)), str(getattr(right, op))]

@pytest.fixture
def db():
    return "x"
```

`test_options.py`:

```py
def check_db(db: int) -> None: ...  # ok
```

## A binding of a dynamic value is passed beside the fixtures behind it

A binding whose value has a dynamic type, as one `json.loads` gives, or `pytest.importorskip` of a
module that doesn't resolve, may hold a fixture of any name. That is a source that is read: where it
holds a fixture of the name, pytest passes a value of a dynamic type, which a parameter of any type
admits, and where it does not, pytest passes what the scopes further out give.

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

pytest passes the test the `conftest.py`'s `impl` under both modules here, which is what its body
was typed with, so a module that imports a test and holds such a binding is not reported:

`dynamic/conftest.py`:

```py
import pytest

@pytest.fixture
def impl() -> int:
    return 1
```

`dynamic/test_dynamic_a.py`:

```py
def test_x(impl) -> None:
    reveal_type(impl)  # revealed: int
```

`dynamic/test_dynamic_b.py`:

```py
import json
from test_dynamic_a import test_x

odf = json.loads("{}")
```

A binding that holds either a dynamic value or `None` is read the same way:

`dynamic/test_dynamic_c.py`:

```py
import json
import os
from test_dynamic_a import test_x

odf = json.loads("{}") if os.environ.get("ODF") is not None else None
```

The fixture behind the binding is checked as any other is. Here the `conftest.py`'s `db` provides a
`str` wherever `db` holds no fixture, which a parameter annotated `int` does not admit, whether it
is a test's, a fixture's, or a test's whose class holds the binding:

`behind/conftest.py`:

```py
import pytest

@pytest.fixture
def db():
    return "a string"
```

`behind/test_behind.py`:

```py
import json
import pytest

db = json.loads("{}").get("db")

@pytest.fixture
# error: [inconsistent-fixture-type] "Fixture `client` is set up for `test_client` collected under `behind/test_behind.py`, where `db` provides `Unknown | str`"
def client(db: int) -> int:
    return db

def test_client(client) -> None: ...

# error: [inconsistent-fixture-type] "`test_it` is collected under `behind/test_behind.py`, where `db` provides `Unknown | str`, but its body was typed with `int`"
def test_it(db: int) -> None: ...

class TestAttribute:
    db = json.loads("{}").get("db")

    # error: [inconsistent-fixture-type] "`test_class` is collected under `behind/test_behind.py::TestAttribute`, where `db` provides `Unknown | str`"
    def test_class(self, db: int) -> None: ...
```

A source behind the binding that the checker cannot read is reported as unverifiable, as it would be
without the binding:

`unread/conftest.py`:

```py
import pytest

for name in ["impl"]:
    globals()[name] = pytest.fixture(lambda: "s", name=name)
```

`unread/test_unread_a.py`:

```py
import pytest

@pytest.fixture
def impl() -> int:
    return 1

# error: [unverifiable-fixture-type] "`test_x` is collected under `unread/test_unread_b.py`, where `unread/conftest.py` may hold a fixture `impl` the checker does not read"
def test_x(impl) -> None:
    reveal_type(impl)  # revealed: int
```

`unread/test_unread_b.py`:

```py
import json
from test_unread_a import test_x

data = json.loads("{}")
```

## A binding of a module holds no fixture

Before pytest 8.4 any object that carries a fixture marker is a fixture, and a module carries one
only through its own namespace. `pytest.importorskip` and `importlib.import_module` return the
module a literal name resolves to, so where that module carries no marker a binding of what they
return holds no fixture, and the fixtures behind it are checked:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.outcomes import importorskip as importorskip
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (8, 3, 5)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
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

`/.venv/<path-to-site-packages>/_pytest/outcomes.pyi`:

```pyi
from typing import Any

def importorskip(modname: str, minversion: str | None = None, reason: str | None = None) -> Any: ...
```

`modules/conftest.py`:

```py
import pytest

@pytest.fixture
def db() -> int:
    return 1
```

`modules/test_modules.py`:

```py
import importlib
import pytest
from pytest import importorskip as skip_without

json = pytest.importorskip("json")
decoder = importlib.import_module("json.decoder")
abc = skip_without("collections.abc", minversion="1")

reveal_type(json)  # revealed: <module 'json'>
reveal_type(abc)  # revealed: <module 'collections.abc'>

def test_db(db: int) -> None:
    reveal_type(db)  # revealed: int

# error: [invalid-fixture-type] "Fixture `db` provides `int`, but the parameter is annotated `str`"
def test_str(db: str) -> None: ...
```

A module still may be a fixture where it may carry the attribute pytest reads its marker from,
`_pytestfixturefunction`: through what it binds or writes to its namespace, a module `__getattr__`,
or a class assigned to its `__class__`:

`marked.py`:

```py
_pytestfixturefunction = None
```

`swapped.py`:

```py
import sys
import types

class Swapped(types.ModuleType): ...

sys.modules[__name__].__class__ = Swapped
```

`lazy.py`:

```py
def __getattr__(name: str) -> object:
    return None
```

`modules/test_marked.py`:

```py
import pytest

marked = pytest.importorskip("marked")
lazy = pytest.importorskip("lazy")
swapped = pytest.importorskip("swapped")

# error: [unverifiable-fixture-type] "`test_db` is collected under `modules/test_marked.py`, where `modules/test_marked.py` may hold a fixture `db` the checker does not read, so `db` cannot be verified against `int`, the type its body was typed with"
def test_db(db: int) -> None: ...
```

A name that doesn't resolve leaves the call's type the stub's `Any`, a dynamic value that may hold a
fixture of any name:

`modules/test_unresolved.py`:

```py
import pytest

odf = pytest.importorskip("odf")

# error: [inconsistent-fixture-type] "`test_str` is collected under `modules/test_unresolved.py`, where `db` provides `Unknown | int`, but its body was typed with `str`"
def test_str(db: str) -> None: ...
```

## A fixture asking for a plugin's fixture is passed it, behind which there is none

A fixture of a plugin that asks for `request` may ask for any fixture while it is set up, so what a
fixture asks for while that happens is checked at each fixture of its name that pytest may give.
Here `tmp_path` hands `request` to a function, which may ask for any fixture through it. Behind a
plugin's fixture of a name that no other plugin provides there is none, so a fixture that asks for
pytest's own `tmp_path` is passed it and nothing else, and nothing about it is unverifiable:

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

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ("tmpdir",)
builtin_plugins = {*default_plugins, "pytester"}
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

`/.venv/<path-to-site-packages>/_pytest/tmpdir.py`:

```py
import pytest

@pytest.fixture
def tmp_path(request) -> bytes:
    return make(request)

def make(request) -> bytes:
    return b""
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def workdir(tmp_path) -> bytes:  # ok
    return tmp_path
```

`test_workdir.py`:

```py
def test_x(workdir) -> None:
    reveal_type(workdir)  # revealed: bytes
```

## A fixture is not passed one that cannot be set up without it

An autouse fixture that hands `request` to a function may ask for any fixture, in any order, so what
a fixture asks for is checked at each fixture of the name that pytest may give it:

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

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins}
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, autouse: bool = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, autouse: bool = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`conftest.py`:

```py
import pytest

def use(request) -> None: ...
@pytest.fixture(autouse=True)
def opener(request) -> None:
    use(request)

@pytest.fixture
def flow() -> bytes:
    return b""

@pytest.fixture
def outer() -> int:
    return 0
```

`TestDirect.flow` asks for `helper`. Where `helper` is asked for first, asking for that `flow` leads
back to `helper`, which pytest refuses as a recursive dependency. So `helper` is only ever passed
the `flow` of `conftest.py`:

`test_direct.py`:

```py
import pytest

@pytest.fixture
def helper(flow: bytes) -> int:  # ok
    return 1

class TestDirect:
    @pytest.fixture
    def flow(self, helper) -> str:
        return ""

    def test_flow(self, flow: str) -> None: ...
```

It may lead back through another fixture:

`test_through.py`:

```py
import pytest

@pytest.fixture
def helper(flow: bytes) -> int:  # ok
    return 1

@pytest.fixture
def middle(helper) -> int:
    return 1

class TestThrough:
    @pytest.fixture
    def flow(self, middle) -> str:
        return ""

    def test_flow(self, flow: str) -> None: ...
```

Where `conftest.py` has a fixture of the asking one's name too, the class's `flow` is given that
one, and can be set up:

`test_overriding.py`:

```py
import pytest

@pytest.fixture
# error: [inconsistent-fixture-type] "Fixture `outer` is set up for `test_flow` collected under `test_overriding.py::TestOverriding`, where `flow` provides `str`, but its body was typed with `bytes`"
def outer(flow: bytes) -> int:
    return 1

class TestOverriding:
    @pytest.fixture
    def flow(self, outer) -> str:
        return ""

    def test_flow(self, flow: str) -> None: ...
```

A name passed to `getfixturevalue` may not be asked for, so it does not rule the fixture out:

`test_dynamic.py`:

```py
import pytest

@pytest.fixture
# error: [inconsistent-fixture-type] "Fixture `helper` is set up for `test_flow` collected under `test_dynamic.py::TestDynamic`, where `flow` provides `str`, but its body was typed with `bytes`"
def helper(flow: bytes) -> int:
    return 1

class TestDynamic:
    @pytest.fixture
    def flow(self, request) -> str:
        if False:
            request.getfixturevalue("helper")
        return ""

    def test_flow(self, flow: str) -> None: ...
```

pytest registers a fixture for each module and each name that holds it, so it sets up one that is
held twice again while it is being set up. Here `shared` asks for `flow`, which asks for `shared`,
which is given the other one:

`held/conftest.py`:

```py
import pytest

@pytest.fixture
# error: [inconsistent-fixture-type] "Fixture `shared` is set up for `test_flow` collected under `held/test_imported.py::TestImported`, where `flow` provides `str`, but its body was typed with `bytes`"
def shared(flow: bytes) -> int:
    return 1
```

`held/test_imported.py`:

```py
import pytest
from held.conftest import shared

class TestImported:
    @pytest.fixture
    def flow(self, shared) -> str:
        return ""

    def test_flow(self, flow: str) -> None: ...
```

`test_two_names.py`:

```py
import pytest

@pytest.fixture
# error: [inconsistent-fixture-type] "Fixture `helper` is set up for `test_flow` collected under `test_two_names.py::TestTwoNames`, where `flow` provides `str`, but its body was typed with `bytes`"
def helper(flow: bytes) -> int:
    return 1

other_helper = helper

class TestTwoNames:
    @pytest.fixture
    def flow(self, helper) -> str:
        return ""

    def test_flow(self, flow: str) -> None: ...
```

Two fixtures of one module may have one name, where the later one is given the earlier. A request
for `helper` then sets up both before it asks for `flow`, so asking for the `flow` of the class
leads to a third `helper`, which there is none of:

`test_same_name.py`:

```py
import pytest

@pytest.fixture(name="helper")
def first(flow: bytes) -> int:  # ok
    return 1

@pytest.fixture(name="helper")
def second(helper) -> int:
    return 1

class TestSameName:
    @pytest.fixture
    def flow(self, helper) -> str:
        return ""

    def test_flow(self, flow: str) -> None: ...
```

Where `conftest.py` has one of the name too, that is the third:

`test_same_name_overriding.py`:

```py
import pytest

@pytest.fixture(name="outer")
# error: [inconsistent-fixture-type] "Fixture `first` is set up for `test_flow` collected under `test_same_name_overriding.py::TestSameName`, where `flow` provides `str`, but its body was typed with `bytes`"
def first(flow: bytes) -> int:
    return 1

@pytest.fixture(name="outer")
def second(outer) -> int:
    return 1

class TestSameName:
    @pytest.fixture
    def flow(self, outer) -> str:
        return ""

    def test_flow(self, flow: str) -> None: ...
```

## Two fixtures one attribute may hold each override the one further out

A name bound in both branches of an `if` holds one fixture or the other when pytest reads the
module. Neither overrides the other, so each is given the fixture of `conftest.py`:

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

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins}
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, name: str | None = None) -> FixtureFunctionMarker: ...
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def value() -> bytes:
    return b""
```

`test_branches.py`:

```py
import pytest

def flag() -> bool:
    return True

if flag():
    @pytest.fixture
    def value(value) -> int:
        reveal_type(value)  # revealed: bytes
        return 1

else:
    @pytest.fixture
    def value(value) -> str:
        reveal_type(value)  # revealed: bytes
        return ""

def test_value(value) -> None:
    reveal_type(value)  # revealed: int | str
```

The same holds in a class:

`test_class_branches.py`:

```py
import pytest

def flag() -> bool:
    return True

class TestBranches:
    if flag():
        @pytest.fixture
        def value(self, value) -> int:
            reveal_type(value)  # revealed: bytes
            return 1

    else:
        @pytest.fixture
        def value(self) -> str:
            return ""

    def test_value(self, value) -> None:
        reveal_type(value)  # revealed: int | str
```

## A fixture that asks for its own name is given the one registered before it

pytest registers a fixture for each attribute of a module that holds one, in the sorted order of the
attributes, after those of `conftest.py`. The last is given the one before it, and the first is
given the fixture of `conftest.py`:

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

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins}
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(function: Callable[..., Any], *, name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, name: str | None = None) -> FixtureFunctionMarker: ...
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def value() -> bytes:
    return b""
```

`test_attributes.py`:

```py
import pytest

@pytest.fixture(name="value")
def value_2(value) -> str:
    reveal_type(value)  # revealed: int
    return ""

@pytest.fixture(name="value")
def value_1(value) -> int:
    reveal_type(value)  # revealed: bytes
    return 1

def test_value(value) -> None:
    reveal_type(value)  # revealed: str
```

A fixture that two attributes hold is registered for both. Here `wrapped` is registered as
`connection`, then `value` is, then `wrapped` again, which is the one a test is given:

`test_two_attributes.py`:

```py
import pytest

@pytest.fixture
def value() -> int:
    return 1

@pytest.fixture(name="value")
def wrapped(value) -> str:
    reveal_type(value)  # revealed: int
    return ""

connection = wrapped

def test_value(value) -> None:
    reveal_type(value)  # revealed: str
```

A module that imports a fixture of its `conftest.py` registers it after every fixture of the
`conftest.py`, even one that shadows it there:

`imported/conftest.py`:

```py
import pytest

@pytest.fixture(name="value")
def value_1(value: str) -> int:  # ok
    return 1

@pytest.fixture(name="value")
def value_2() -> str:
    return ""
```

`imported/test_imported.py`:

```py
from imported.conftest import value_1

def test_value(value) -> None:
    reveal_type(value)  # revealed: int
```

## A test that asks for `request` may use any fixture it sees

`request.getfixturevalue` looks a fixture up for the test by a name the checker does not read, so a
fixture `test_b.py` imports may be set up for a test of `test_b.py`, with `test_b.py`'s fixtures.
Its body is typed with what its own module gives it, and a test that names it in a string is checked
as one that asks for it by a parameter:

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

`test_a.py`:

```py
import pytest

@pytest.fixture
def base() -> int:
    return 1

@pytest.fixture
# error: [inconsistent-fixture-type] "Fixture `impl` is set up for `test_dynamic` collected under `test_b.py`, where `base` provides `str`, but its body was typed with `int`"
def impl(base):
    reveal_type(base)  # revealed: int
    return base

def test_uses(impl) -> None: ...
```

`test_b.py`:

```py
import pytest
from test_a import impl

@pytest.fixture
def base() -> str:
    return "s"

def test_dynamic(request) -> None:
    request.getfixturevalue("impl")
```

## A fixture named by a string

A test also asks for a fixture by naming it in a string: an argument of a `usefixtures` mark, which
pytest looks up for each test the mark applies to as it looks up a parameter of the test, and the
argument of `request.getfixturevalue`, which it looks up as the call runs, from the node the test is
collected under, for the test or the fixture whose `request` it is:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import FixtureLookupError as FixtureLookupError
from _pytest.fixtures import FixtureRequest as FixtureRequest
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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

class FixtureLookupError(LookupError): ...

class FixtureRequest:
    param: Any
    fixturenames: list[str]
    def getfixturevalue(self, argname: str) -> Any: ...

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def base() -> str:
    return ""
```

A name pytest finds no fixture of is reported as a parameter of that name would be. pytest fails the
test a mark applies to as it sets it up, and the call as it runs:

`test_unknown.py`:

```py
import pytest

pytestmark = pytest.mark.usefixtures("module_wide")  # error: [unknown-fixture] "No fixture named `module_wide` is defined"

@pytest.mark.usefixtures("base", "nosuch")  # error: [unknown-fixture] "No fixture named `nosuch` is defined"
def test_marked() -> None: ...

@pytest.mark.usefixtures("on_class")  # error: [unknown-fixture] "No fixture named `on_class` is defined"
class TestMarked:
    pytestmark = [pytest.mark.usefixtures("in_class")]  # error: [unknown-fixture] "No fixture named `in_class` is defined"

    def test_method(self) -> None: ...

def test_called(request) -> None:
    request.getfixturevalue("base")  # ok
    request.getfixturevalue("missing")  # error: [unknown-fixture] "No fixture named `missing` is defined"
```

`request.getfixturevalue` returns what the fixture provides, the type a parameter of the name is
given. Only a name written as a string is looked up, on the `request` pytest gives a test or a
fixture, wherever in it the call is made. The `request` a helper is handed may be any test's:

`test_typed.py`:

```py
import pytest

def test_typed(request) -> None:
    reveal_type(request.getfixturevalue("base"))  # revealed: str
    reveal_type(request.getfixturevalue("request"))  # revealed: FixtureRequest
    load = lambda: request.getfixturevalue("base")
    reveal_type(load())  # revealed: str

NAME: str = "base"

def test_unread(request) -> None:
    reveal_type(request.getfixturevalue(NAME))  # revealed: Any

def helper(request: pytest.FixtureRequest) -> None:
    reveal_type(request.getfixturevalue("base"))  # revealed: Any
    request.getfixturevalue("missing")  # ok
```

A name a `parametrize` mark passes the test directly is given the mark's value, as the parameter is:

`test_parametrized.py`:

```py
import pytest

@pytest.mark.parametrize("x", [1, 2])
def test_parametrized(x, request) -> None:
    reveal_type(request.getfixturevalue("x"))  # revealed: Literal[1, 2]
```

A fixture that overrides another of its name finds it when it asks for its own name, and the one a
nearer module gives is found over the conftest's:

`test_override.py`:

```py
import pytest

@pytest.fixture
def base(request) -> int:
    reveal_type(request.getfixturevalue("base"))  # revealed: str
    return 1

@pytest.fixture
def derived(request):
    request.getfixturevalue("absent")  # error: [unknown-fixture] "No fixture named `absent` is defined"
    return request.getfixturevalue("base")

@pytest.mark.usefixtures("base")
def test_derived(derived) -> None:
    reveal_type(derived)  # revealed: int
```

A test collected under several nodes is reported where one of them finds no fixture of the name,
though another does. The value is typed with what the test's home finds, here nothing, so it is left
as pytest declares it:

`test_abstract.py`:

```py
import pytest

class TestAbstract:
    # error: [unknown-fixture] "No fixture named `only_in_subclass` is defined for the test collected under `test_abstract.py::TestAbstract`"
    @pytest.mark.usefixtures("only_in_subclass")
    def test_marked(self) -> None: ...
    def test_called(self, request) -> None:
        # error: [unknown-fixture] "No fixture named `only_in_subclass` is defined for the test collected under `test_abstract.py::TestAbstract`"
        reveal_type(request.getfixturevalue("only_in_subclass"))  # revealed: Any

class TestConcrete(TestAbstract):
    @pytest.fixture
    def only_in_subclass(self) -> int:
        return 1
```

`request.getfixturevalue` raises `FixtureLookupError` where it finds no fixture, at the call, which
code may catch or may not reach, so a call is reported only where the failure certainly fails the
test: the call runs whenever the function runs on past what comes before it, in no `try` or `with`,
and pytest does not expect the test to fail, as an `xfail` mark has it do:

`test_escapes.py`:

```py
import pytest

def test_caught(request) -> None:
    try:
        request.getfixturevalue("caught")  # ok
    except pytest.FixtureLookupError:
        pass

def test_guarded(request) -> None:
    if "guarded" in request.fixturenames:
        request.getfixturevalue("guarded")  # ok
    found = "either" in request.fixturenames and request.getfixturevalue("either")  # ok

EARLY: bool = True

def test_returns_first(request) -> None:
    if EARLY:
        return
    request.getfixturevalue("late")  # ok

def test_nested(request) -> None:
    load = lambda: request.getfixturevalue("deferred")  # ok

@pytest.mark.xfail(raises=pytest.FixtureLookupError)
def test_expected(request) -> None:
    request.getfixturevalue("expected")  # ok
```

pytest refuses to set a fixture declared with `params` up for a test that does not parametrize it,
which it does only for a name the test asks for before it runs. Where it does, the value is what the
unannotated fixture provides, its returned `request.param` promoted as an undeclared attribute's
value would be:

`test_params.py`:

```py
import pytest

@pytest.fixture(params=[1, "a"])
def choice(request):
    return request.param

def test_outside(request) -> None:
    # error: [unknown-fixture] "Fixture `choice` declares `params`, but the test does not parametrize it"
    reveal_type(request.getfixturevalue("choice"))  # revealed: Any

def test_inside(request, choice) -> None:
    reveal_type(request.getfixturevalue("choice"))  # revealed: int | str
```

A name a module's `pytestmark` parametrizes is given its values, as the parameter is:

`test_module_parametrized.py`:

```py
import pytest

pytestmark = pytest.mark.parametrize("ratio", [1.5])

def test_ratio(request, ratio) -> None:
    reveal_type(request.getfixturevalue("ratio"))  # revealed: float
    reveal_type(ratio)  # revealed: float
```

A test whose marks come from something besides the marks written above it may be parametrized by the
names its strings ask for, so they are not reported: a module that applies a mark to what it binds
the test to, or a decorator that applies one. Neither is a parameter of such a test:

`test_marked_later.py`:

```py
import pytest

@pytest.mark.usefixtures("rebound")  # ok
def test_rebound(request) -> None:
    request.getfixturevalue("rebound")  # ok

test_rebound = pytest.mark.parametrize("rebound", [5])(test_rebound)

def parametrizing(function):
    return pytest.mark.parametrize("decorated", [4])(function)

@parametrizing
@pytest.mark.usefixtures("decorated")  # ok
def test_decorated(request, decorated) -> None:  # ok
    request.getfixturevalue("decorated")  # ok
```

pytest gives a fixture what it asks for against the fixtures it is setting up as it asks: a fixture
asked for by a fixture that overrides another of its name is given the overridden one when it asks
for that name, as the overriding one is still being set up. A request that may be made so is left
untyped, by a parameter or by `getfixturevalue`, and so is one that takes part in a cycle, which
pytest refuses:

`test_chain.py`:

```py
import pytest

@pytest.fixture
def helper(request):
    reveal_type(request.getfixturevalue("base"))  # revealed: Any
    return 1

@pytest.fixture
def helper_parameter(base):
    reveal_type(base)  # revealed: base@helper_parameter
    return 1

@pytest.fixture
def base(helper, helper_parameter) -> int:
    return 1

def test_chain(base) -> None: ...
@pytest.fixture
def ping(request):
    return [request.getfixturevalue("pong")]

@pytest.fixture
def pong(request):
    return request.getfixturevalue("ping")

def test_cycle(request) -> None:
    reveal_type(request.getfixturevalue("pong"))  # revealed: Any
```

A string of a class's mark asks for the tests of each class that collects them, and is reported
naming the node pytest finds no fixture under:

`test_shared_mark.py`:

```py
import pytest

class Mixin:
    # error: [unknown-fixture] "No fixture named `mixed` is defined for the test collected under `test_shared_mark.py::TestWithout`"
    pytestmark = pytest.mark.usefixtures("mixed")

class TestWith(Mixin):
    @pytest.fixture
    def mixed(self) -> int:
        return 1

    def test_with(self) -> None: ...

class TestWithout(Mixin):
    def test_without(self) -> None: ...
```

A `.by` module names fixtures the same way:

`test_based.by`:

```by
import pytest

@pytest.mark.usefixtures("nosuch")  # error: [unknown-fixture] "No fixture named `nosuch` is defined"
def test_marked() -> None: ...

def test_called(request) -> None:
    reveal_type(request.getfixturevalue("base"))  # revealed: str
```

## A test module another names as a plugin gives its fixtures there

A session that registers a test module as a plugin, as `pytest_plugins` in a `conftest.py` does,
gives its fixtures to the tests of every module it runs, which look the fixtures' requests up with
their own fixtures. A fixture's body is typed with what its own module gives it, which what the
tests of another module pass it is checked against:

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
pytest_plugins = ["test_a"]
```

`test_a.py`:

```py
import pytest

@pytest.fixture
def base() -> int:
    return 1

@pytest.fixture
# error: [inconsistent-fixture-type] "Fixture `wrap` is set up for `test_b` collected under `test_b.py`, where `base` provides `str`"
def wrap(base):
    reveal_type(base)  # revealed: int
    return base

def test_a(wrap) -> None: ...
```

`test_b.py`:

```py
import pytest

@pytest.fixture
def base() -> str:
    return "s"

def test_b(wrap) -> None: ...
```

## A class `type` makes collects its bases' tests

`type("TestDynamic", (TestBase,), {})` holds the tests of `TestBase` and nothing else, so they are
collected from `test_b.py` as `TestBase` would be. A class of a `type[...]` may be any subclass,
whose attributes may give the tests any fixture. Neither changes what the tests' bodies are typed
with, which is what their home gives them. What `test_b.py`'s fixture gives the tests collected
there is checked against it, and what a class that cannot be seen may give is not known:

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

`test_a.py`:

```py
import pytest

@pytest.fixture
def impl() -> int:
    return 1

class TestBase:
    # error: [inconsistent-fixture-type] "`test_impl` is collected under `test_b.py::TestDynamic`, where `impl` provides `str`"
    def test_impl(self, impl) -> None:
        reveal_type(impl)  # revealed: int

class TestOpen:
    # error: [unverifiable-fixture-type] "`test_open` is collected under `test_b.py::TestPicked`, where a class the checker does not see is collected there"
    def test_open(self, impl) -> None:
        reveal_type(impl)  # revealed: int
```

`test_b.py`:

```py
import pytest
from test_a import TestBase as _Base, TestOpen as _Open

TestDynamic = type("TestDynamic", (_Base,), {})

def pick() -> type[_Open]:
    return _Open

TestPicked = pick()

@pytest.fixture
def impl() -> str:
    return "s"
```

## A test method inherited from a class pytest does not collect

pytest collects the test methods a collected class inherits from a class it does not collect itself.
Such a method is not a test where it is written: the classes that inherit it may be anywhere in the
project, so its parameters are typed as any function's are. What pytest gives them is still checked
where a subclass collects the method:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark import param as param
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.outcomes import importorskip as importorskip, skip as skip

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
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

`/.venv/<path-to-site-packages>/_pytest/outcomes.pyi`:

```pyi
from typing import Any, NoReturn

def skip(reason: str = "", *, allow_module_level: bool = False) -> NoReturn: ...
def importorskip(modname: str, minversion: str | None = None, reason: str | None = None) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/mark/__init__.pyi`:

```pyi
def param(*values: object, marks: object = (), id: str | None = None) -> object: ...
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
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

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

`test_inherited.py`:

```py
import pytest

@pytest.fixture
def thing() -> int:
    return 1

class Mixin:
    def test_inherited(self, thing, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        reveal_type(thing)  # revealed: thing@test_inherited

class TestCollected(Mixin):
    pass
```

The class may be in a module of its own, which pytest does not collect:

`helpers.py`:

```py
class HelperMixin:
    def test_from_helper(self, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        ...
```

`test_helper_mixin.py`:

```py
from helpers import HelperMixin

class TestWithHelper(HelperMixin):
    pass
```

A method a collected class binds again under a name pytest collects is a test there too, whatever
its own name, bound directly or through a call that returns it:

`aliases.py`:

```py
class Base:
    def helper(self, value, missing_aliased) -> None:  # error: [unknown-fixture]
        reveal_type(value)  # revealed: value@helper

def keep(function):
    return function

class Kept:
    def other(self, value) -> None:
        reveal_type(value)  # revealed: value@other
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def value() -> int:
    return 1
```

`test_aliases.py`:

```py
from aliases import Base, Kept, keep

class TestAlias(Base):
    test_helper = Base.helper

class TestKept(Kept):
    test_other = keep(Kept.other)
```

A name a `for` statement, a walrus, an unpacking or a `match` capture rebinds no longer holds the
class, whatever its `class` statement declares:

`test_rebound.py`:

```py
class TestFor:
    def test_for(self, missing) -> None:  # no diagnostic
        ...

for TestFor in [None]:  # error: [invalid-assignment]
    pass

class TestWalrus:
    def test_walrus(self, missing) -> None:  # no diagnostic
        ...

(TestWalrus := None)  # error: [invalid-assignment]

class TestUnpacked:
    def test_unpacked(self, missing) -> None:  # no diagnostic
        ...

TestUnpacked, other = None, 1  # error: [invalid-assignment]

class TestCaptured:
    def test_captured(self, missing) -> None:  # no diagnostic
        ...

match None:
    case TestCaptured:  # error: [invalid-assignment]
        pass
```

## A test class pytest leaves out as abstract

pytest leaves out a class `inspect.isabstract` says is abstract: one whose metaclass is `ABCMeta`
and whose `__abstractmethods__` names a member. Its methods are not tests where they are written, so
their parameters are typed as any function's are. `@abstractmethod` without `ABCMeta` makes no class
abstract:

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

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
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
def fixture(function: Callable[..., Any], *, scope: str = ..., name: str | None = None) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., name: str | None = None) -> FixtureFunctionMarker: ...
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def number() -> int:
    return 1
```

`test_abstract.py`:

```py
import abc

class TestAbstract(abc.ABC):
    @abc.abstractmethod
    def make(self) -> int: ...
    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: number@test_it

class TestImplemented(TestAbstract):
    def make(self) -> int:
        return 1

    def test_own(self, number) -> None:
        reveal_type(number)  # revealed: int

class TestWithoutABCMeta:
    @abc.abstractmethod
    def make(self) -> int: ...
    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: int
```

`ABCMeta` reads each member's `__isabstractmethod__`. A `classmethod`, a `staticmethod` and a pytest
mark keep the `__isabstractmethod__` of the function they are given, and a `property` has one of its
accessors':

`test_kept.py`:

```py
import abc
import pytest

class TestClassmethod(abc.ABC):
    @classmethod
    @abc.abstractmethod
    def make(cls) -> int: ...
    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: number@test_it

class TestMarked(abc.ABC):
    @pytest.mark.slow
    @abc.abstractmethod
    def make(self) -> int: ...
    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: number@test_it

class TestSetter(abc.ABC):
    @property
    def size(self) -> int:
        return 1

    @size.setter
    @abc.abstractmethod
    def size(self, value: int) -> None: ...
    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: number@test_it
```

`functools.cached_property` has no `__isabstractmethod__`, so it makes no member abstract:

`test_cached.py`:

```py
import abc
import functools

class TestCached(abc.ABC):
    @functools.cached_property
    @abc.abstractmethod
    def size(self) -> int: ...
    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: int
```

Any other decorator is read without being applied: one whose declared return is the type of its
argument gives that argument back, and the value any other returns is abstract as its return type's
`__isabstractmethod__` says. A return type that declares no such attribute makes a concrete method's
value concrete, but says nothing of an abstract one's: `functools.update_wrapper` copies the
attribute onto the wrapper it makes, so a wrapper of `functools.wraps`, `functools.cache` or
`functools.lru_cache` is as abstract as what it wraps, and a value of another type may be such a
wrapper too. Where the types leave it unknown whether the class is abstract, it is unknown whether
pytest collects it, and its methods are not tests where they are written:

`test_decorated.py`:

```py
import abc
import functools
from typing import Any, Callable, TypeVar

F = TypeVar("F", bound=Callable[..., Any])

def keep(function: F) -> F:
    return function

def wrap(function):
    @functools.wraps(function)
    def wrapper(*args, **kwargs):
        return function(*args, **kwargs)

    return wrapper

class TestKept(abc.ABC):
    @keep
    @abc.abstractmethod
    def make(self) -> int: ...
    def test_it(self, number, missing) -> None:  # no diagnostic
        reveal_type(number)  # revealed: number@test_it

class TestWrapped(abc.ABC):
    @wrap
    @abc.abstractmethod
    def make(self) -> int: ...
    def test_it(self, number, missing) -> None:  # no diagnostic
        reveal_type(number)  # revealed: number@test_it

class TestCached(abc.ABC):
    @functools.cache
    @abc.abstractmethod
    def make(self) -> int: ...
    def test_it(self, number, missing) -> None:  # no diagnostic
        reveal_type(number)  # revealed: number@test_it
```

`functools.wraps(wrapped)` and `functools.update_wrapper(wrapper, wrapped)` update the wrapper's
`__dict__` with the one of `wrapped`, where `abstractmethod` sets `__isabstractmethod__`, so the
wrapper is abstract when `wrapped` is, and otherwise as it was:

`test_wrapped.py`:

```py
import abc
import functools

@abc.abstractmethod
def contract() -> int: ...
def implementation() -> int:
    return 1

class TestWrapsAbstract(abc.ABC):
    @functools.wraps(contract)
    def make(self) -> int:
        return 1

    def test_it(self, number, missing) -> None:  # no diagnostic
        reveal_type(number)  # revealed: number@test_it

class TestWrapsConcrete(abc.ABC):
    @functools.wraps(implementation)
    def make(self) -> int:
        return 1

    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: int

def build(self) -> int:
    return 1

class TestUpdated(abc.ABC):
    make = functools.update_wrapper(build, contract)

    def test_it(self, number, missing) -> None:  # no diagnostic
        reveal_type(number)  # revealed: number@test_it
```

`test_decorated_types.py`:

```py
import abc
import functools
from typing import Any, Callable

class Concrete:
    def __call__(self) -> int:
        return 1

def make_concrete(function: Callable[..., Any]) -> Concrete:
    return Concrete()

def to_callable(function: Callable[..., Any]) -> Callable[..., Any]:
    return function

def wrap_typed(function: Callable[..., Any]) -> Callable[..., Any]:
    @functools.wraps(function)
    def wrapper(*args: Any, **kwargs: Any) -> Any:
        return function(*args, **kwargs)

    return wrapper

class Flagged:
    __isabstractmethod__: bool

    def __call__(self) -> int:
        return 1

def flag(function: Callable[..., Any]) -> Flagged:
    return Flagged()

class TestReplacedConcrete(abc.ABC):
    @make_concrete
    def make(self) -> int:
        return 1

    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: int

class TestReplacedAbstract(abc.ABC):
    @make_concrete
    @abc.abstractmethod
    def make(self) -> int: ...
    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: number@test_it

class TestCallable(abc.ABC):
    @to_callable
    @abc.abstractmethod
    def make(self) -> int: ...
    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: number@test_it

class TestWrappedTyped(abc.ABC):
    @wrap_typed
    @abc.abstractmethod
    def make(self) -> int: ...
    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: number@test_it

class TestFlagged(abc.ABC):
    @flag
    def make(self) -> int:
        return 1

    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: number@test_it
```

`abstractmethod` sets `__isabstractmethod__` on whatever it is given, a class too:

`test_abstract_class_member.py`:

```py
import abc

class TestAbstractMember(abc.ABC):
    @abc.abstractmethod
    class Member: ...

    def test_it(self, number, missing) -> None:  # no diagnostic
        reveal_type(number)  # revealed: number@test_it
```

A name assigned a value is read the same way, a call given one value as a decorator applied to it:

`test_assigned.py`:

```py
import abc

def build(self) -> int:
    return 1

class TestAssigned(abc.ABC):
    make = abc.abstractmethod(build)

    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: number@test_it
```

A member a subclass inherits is abstract as `getattr` finds it on the subclass, so a base earlier in
the MRO that binds the name concretely implements it, and `__getattr__` does not:

`test_inherited_members.py`:

```py
import abc

class Contract(abc.ABC):
    @abc.abstractmethod
    def make(self) -> int: ...

class Implementation:
    def make(self) -> int:
        return 1

class Fallback:
    def __getattr__(self, name: str) -> int:
        return 1

class TestMixedIn(Implementation, Contract):
    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: int

class TestFallback(Fallback, Contract):
    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: number@test_it
```

Each name of a class's `__slots__` is a member descriptor `type` puts in its namespace, which
replaces an inherited abstract method. Where `__slots__` isn't read, whether it does is unknown:

`test_slots.py`:

```py
import abc

class Contract(abc.ABC):
    @abc.abstractmethod
    def make(self) -> int: ...

def names() -> tuple[str, ...]:
    return ("make",)

class TestSlotted(Contract):
    __slots__ = ("make",)

    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: int

class TestUnreadSlots(Contract):
    __slots__ = names()

    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: number@test_it
```

A name the class body may leave unbound is the class's own value where it is bound, and what the
class inherits where it is not, so it is abstract only where both are:

`test_maybe_unbound.py`:

```py
import abc
import os
import sys

class Contract(abc.ABC):
    @abc.abstractmethod
    def make(self) -> int: ...

class TestLoop(abc.ABC):
    for _index in range(2):
        pass

    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: int

class TestTry(abc.ABC):
    try:
        import os as _os
    except ImportError:
        pass

    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: int

class TestVersioned(abc.ABC):
    if sys.version_info >= (3, 12):
        def helper(self) -> int:
            return 1

    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: int

class TestConditional(abc.ABC):
    if "FAST" in os.environ:
        def helper(self) -> int:
            return 1

    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: int

class TestNeverRuns(abc.ABC):
    while False:
        value = 1

    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: int

class TestNeverRunsInherited(Contract):
    while False:
        make = 1

    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: number@test_it

class TestMaybeImplemented(Contract):
    if "FAST" in os.environ:
        def make(self) -> int:
            return 1

    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: number@test_it
```

Writing `__abstractmethods__` after the class is made leaves it unknown:

`test_rewritten.py`:

```py
import abc

class TestRewritten(abc.ABC):
    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: number@test_it

TestRewritten.__abstractmethods__ = frozenset({"make"})
```

basedpython's `abstract class` gives the class no `ABCMeta`, so pytest collects a test class written
so. An `abstract def` reads through to a member a later class of the MRO implements:

`test_basedpython.by`:

```by
import abc

abstract class TestPlain:
    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: int

abstract class Contract(abc.ABC):
    abstract def make(self) -> int

class Implementation:
    def make(self) -> int:
        return 1

class TestForwarded(Contract, Implementation):
    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: int

class TestUnimplemented(Contract):
    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: number
```

`basedpython_extensions.abstract` is `abc.abstractmethod` on a method, and gives a class back as it
is, so a test class it decorates is collected, and so is one that holds a class it decorates:

`/.venv/<path-to-site-packages>/basedpython_extensions/__init__.py`:

```py
def abstract[T](declaration: T, /) -> T:
    return declaration
```

`test_extensions.py`:

```py
import abc
from basedpython_extensions import abstract

@abstract
class TestDeclared:
    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: int

class TestHolder(abc.ABC):
    @abstract
    class Helper: ...

    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: int

class TestUnimplemented(abc.ABC):
    @abstract
    def make(self) -> int: ...
    def test_it(self, number) -> None:
        reveal_type(number)  # revealed: number@test_it
```

## A class that declares a fixture holds tests where it is written

A class whose MRO declares a fixture is test code, whether or not pytest collects the class itself,
as `Base` here, whose name is not one pytest collects. Its methods pytest would collect by their
names are tests where they are written, and see the fixtures there:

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

`test_declared.py`:

```py
import pytest

class Base:
    @pytest.fixture
    def db(self) -> str:
        return "db"

    def test_shared(self, db) -> None:
        reveal_type(db)  # revealed: str

    def helper(self, db) -> None:
        reveal_type(db)  # revealed: db@helper

class Derived(Base):
    def test_derived(self, db) -> None:
        reveal_type(db)  # revealed: str

class Plain:
    def test_plain(self, db) -> None:
        reveal_type(db)  # revealed: db@test_plain
```

The class may be generic, as a base shared by test classes of different types often is:

`test_declared_generic.by`:

```by
import pytest

class Database: ...

class Base[M]:
    @pytest.fixture
    def db(self) -> Database:
        return Database()

    def test_shared(self, db):
        reveal_type(db)  # revealed: Database
```

A fixture the base declares abstract, for each test class to override, provides its written return
type. `abstractmethod` gives back the function it marks, so the fixture still calls that function:

`test_declared_abstract.py`:

```py
from abc import ABC, abstractmethod
import pytest

class Database: ...

class Base(ABC):
    @pytest.fixture
    @abstractmethod
    def db(self) -> Database: ...
    def test_shared(self, db) -> None:
        reveal_type(db)  # revealed: Database

class TestMemory(Base):
    @pytest.fixture
    def db(self) -> Database:
        return Database()
```

`.by`'s `abstract` modifier does the same, and what a test assigns from the fixture declares the
attribute it assigns:

`test_declared_abstract_by.by`:

```by
import pytest

class Database: ...

class Base[M]:
    @pytest.fixture
    abstract def db(self) -> Database

    def test_shared(self, db):
        reveal_type(db)  # revealed: Database
        self.seen = db

    def test_seen(self):
        reveal_type(self.seen)  # revealed: Database
```

pytest leaves out a class `inspect.isabstract` calls abstract, so a test class that inherits the
abstract fixture without overriding it is collected only when it isn't an `abc.ABC`. There pytest
calls the fixture's function, whose trivial body returns `None`, and the test that is set up with it
is reported:

`test_inherits_abstract.py`:

```py
from abc import abstractmethod
import pytest

class Database: ...

class Base:
    @pytest.fixture
    @abstractmethod
    def db(self) -> Database: ...

    # snapshot: abstract-method-call
    def test_shared(self, db) -> None:
        reveal_type(db)  # revealed: Database

class TestInherits(Base): ...
```

```snapshot
error[abstract-method-call]: `test_shared` is collected under `test_inherits_abstract.py::TestInherits`, where pytest calls the abstract fixture `db`
  --> src/test_inherits_abstract.py:12:9
   |
 9 |     def db(self) -> Database: ...
   |         -- `db` is an abstract method with a trivial body
10 |
11 |     # snapshot: abstract-method-call
12 |     def test_shared(self, db) -> None:
   |         ^^^^^^^^^^^
13 |         reveal_type(db)  # revealed: Database
14 |
15 | class TestInherits(Base): ...
   |       ------------ pytest collects the test through this name
info: pytest collects a class `inspect.isabstract` doesn't call abstract, and calls the fixture's function there, whose trivial body returns `None`
```

## A node pytest only may collect a test under never fails it

A test pytest may collect under a node types its requests from that node too, but a request that
fails there is reported only where pytest's default run certainly collects the test and sets its
fixtures up.

### A binding only some paths reach

A class bound only on some paths, or one of the classes a union says a binding may hold, may not be
what pytest finds:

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

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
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

`test_a.py`:

```py
import pytest
from typing import reveal_type

@pytest.fixture
def impl() -> int:
    return 1

class TestBase:
    def test_impl(self, impl) -> None:
        reveal_type(impl)  # revealed: int
```

`test_b.py`:

```py
import os

if "RUN_SHARED" in os.environ:
    from test_a import TestBase
```

`test_c.py`:

```py
import os
from test_a import TestBase as _TB

class TestOther:
    def test_o(self) -> None: ...

TestPick = _TB if "RUN_SHARED" in os.environ else TestOther
```

### A module the run leaves out

`collect_ignore` in a `conftest.py`, and `--ignore` in `addopts`, leave a module out of the run:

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

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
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
addopts = "--ignore=vendored"
```

`conftest.py`:

```py
collect_ignore = ["legacy/test_b.py"]
```

`test_a.py`:

```py
import pytest

class TestBase:
    def test_impl(self, mod) -> None: ...

@pytest.fixture
def mod() -> int:
    return 1
```

`legacy/test_b.py`:

```py
from test_a import TestBase
```

`vendored/test_c.py`:

```py
from test_a import TestBase as TestC
```

The test module itself, where nothing leaves it out, still fails a request nothing gives:

`test_d.py`:

```py
def test_d(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

### A test pytest may skip

pytest skips a test before it sets its fixtures up under a `skip` mark, a `skipif` mark whose
condition may hold, and in a module that calls `pytest.skip`:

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

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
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

`test_a.py`:

```py
import pytest

class TestBase:
    @pytest.fixture
    def backend(self) -> int:
        return 1

    # error: [unknown-fixture] "No fixture named `backend` is defined for the test collected under `test_b.py::TestRun`"
    def test_impl(self, backend) -> None: ...
```

`test_b.py`:

```py
import pytest
from test_a import TestBase

class _NoBackend(TestBase):
    backend = None

@pytest.mark.skip(reason="not ready")
class TestSkipped(_NoBackend): ...

@pytest.mark.skipif(False, reason="never")
class TestRun(_NoBackend): ...
```

### Marks, read through what holds them

A mark is read through what holds it, and the arguments every call made of it gives: a name or a
module's attribute bound to `pytest.mark.<name>`, an import of one, an unpacking of a tuple display,
and `with_args`, which gives its arguments as a call does unless it is the name of a mark itself.
What a name holds is read through the definitions of it that may run at runtime, where
`TYPE_CHECKING` is false, and a class body that may not have bound a name yet reads the module's as
it is when the class statement runs. A value that may be a mark by its type, but is not read, may
skip:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark import param as param
from _pytest.mark.structures import MarkDecorator as MarkDecorator, MarkGenerator as MarkGenerator
from _pytest.outcomes import exit as exit, fail as fail, importorskip as importorskip, skip as skip

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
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

`/.venv/<path-to-site-packages>/_pytest/outcomes.pyi`:

```pyi
from typing import Any, NoReturn

class _Skip:
    def __call__(self, reason: str = "", *, allow_module_level: bool = False) -> NoReturn: ...

class _Fail:
    def __call__(self, reason: str = "", pytrace: bool = True) -> NoReturn: ...

class _Exit:
    def __call__(self, reason: str = "", returncode: int | None = None) -> NoReturn: ...

skip: _Skip
fail: _Fail
exit: _Exit

def importorskip(modname: str, minversion: str | None = None, reason: str | None = None) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/mark/__init__.pyi`:

```pyi
from _pytest.mark.structures import ParameterSet

def param(*values: object, marks: object = (), id: str | None = None) -> ParameterSet: ...
```

`/.venv/<path-to-site-packages>/_pytest/mark/structures.pyi`:

```pyi
from typing import Any, Callable, NamedTuple, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class ParameterSet(NamedTuple):
    values: tuple[object, ...]

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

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

`marks.py`:

```py
import pytest

skipme = pytest.mark.skip
P = pytest.mark.parametrize("a", [1])
```

`test_held.py`:

```py
import pytest
import marks
from marks import skipme

parametrize = pytest.mark.parametrize
skipif = pytest.mark.skipif

@parametrize("a", [1, 2])
def test_called(a, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    reveal_type(a)  # revealed: Literal[1, 2]

@skipif(True, reason="always")
def test_skipped(missing) -> None:  # no diagnostic
    ...
@skipif(False, reason="never")
def test_kept(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
@marks.skipme
def test_attribute(missing) -> None:  # no diagnostic
    ...
@marks.P
def test_attribute_parametrize(a, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    reveal_type(a)  # revealed: a@test_attribute_parametrize

@skipme
def test_imported(missing) -> None:  # no diagnostic
    ...
@pytest.mark.skip.with_args(reason="later")
def test_with_args(missing) -> None:  # no diagnostic
    ...
@pytest.mark.with_args("x")
def test_mark_named_with_args(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

`test_scopes.py`:

```py
import os
from typing import TYPE_CHECKING
import pytest

m = pytest.mark.skip
n = pytest.mark.slow

class TestFallback:
    if os.environ.get("X") is not None:
        m = pytest.mark.slow

    @m
    def test_maybe_module(self, missing) -> None:  # no diagnostic
        ...
    @n
    def test_before(self, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        ...

    n = pytest.mark.skip

class TestModuleAtTheTime:
    @m
    def test_skipped_then(self, missing) -> None:  # no diagnostic
        ...

m = pytest.mark.slow

a, b = pytest.mark.skip, pytest.mark.slow

@a
def test_unpacked_skip(missing) -> None:  # no diagnostic
    ...
@b
def test_unpacked_slow(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...

if TYPE_CHECKING:
    runtime = pytest.mark.slow
else:
    runtime = pytest.mark.skip

@runtime
def test_runtime_branch(missing) -> None:  # no diagnostic
    ...

if TYPE_CHECKING:
    checker_only = pytest.mark.slow
else:
    checker_only = pytest.mark.skip

@checker_only
def test_checker_only_branch(missing) -> None:  # no diagnostic
    ...
```

`test_union.py`:

```py
import os
import pytest

def identity(f):
    return f

maybe = pytest.mark.skip if os.environ.get("X") is None else identity

@maybe
def test_union(missing) -> None:  # no diagnostic
    ...
```

A condition is read as it is at runtime, and otherwise by its type, so one that is always false,
such as a comparison of `sys.version_info` that never holds, has the mark do nothing. pytest
evaluates a string condition, which is read only where it is a constant, and reads a `condition=`
alone when it is given. Under a bare `xfail` the missing fixture is reported, although pytest
records an expected failure as it sets the test up:

`test_conditions.py`:

```py
import sys
from typing import TYPE_CHECKING
import pytest

@pytest.mark.skipif(sys.version_info < (3, 0), reason="python 2")
def test_version(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
@pytest.mark.skipif(not TYPE_CHECKING, reason="at runtime")
def test_type_checking(missing) -> None:  # no diagnostic
    ...
@pytest.mark.skipif("False", reason="never")
def test_constant_string(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
@pytest.mark.skipif("sys.platform == 'win32'", reason="windows")
def test_string(missing) -> None:  # no diagnostic
    ...
@pytest.mark.skipif(sys.platform == "win32", reason="windows")
def test_platform(missing) -> None:  # no diagnostic
    ...
@pytest.mark.skipif(True, condition=False, reason="never")
def test_condition_keyword(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
@pytest.mark.xfail(False, run=False)
def test_xfail_false(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
@pytest.mark.xfail
def test_xfail(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

pytest skips a test given no parameter sets, and runs each set under its own marks, so a test is
skipped only maybe when every set may be, a set a name holds or a call returns among them:

`test_sets.py`:

```py
import pytest

@pytest.mark.parametrize("a", [pytest.param(1, marks=pytest.mark.skip)])
def test_every_set(a, missing) -> None:  # no diagnostic
    ...
@pytest.mark.parametrize("a", [pytest.param(1, marks=pytest.mark.skip), 2])
def test_one_set(a, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
@pytest.mark.parametrize("a", [])
def test_no_sets(a, missing) -> None:  # no diagnostic
    ...

SKIPPED = pytest.param(1, marks=pytest.mark.skip)

@pytest.mark.parametrize("a", [SKIPPED])
def test_held_set(a, missing) -> None:  # no diagnostic
    ...
```

A `pytestmark` list that may change after it is made is not read, and neither is one a class body
binds on some paths only:

`test_lists.py`:

```py
import os
import pytest

base = [pytest.mark.slow]
pytestmark = base
base.append(pytest.mark.skip)

def test_changed(missing) -> None:  # no diagnostic
    ...
```

`test_class_list.py`:

```py
import os
import pytest

m = [pytest.mark.skip]

class TestHeldList:
    if os.environ.get("X") is not None:
        m = [pytest.mark.slow]
    pytestmark = m

    def test_held_list(self, missing) -> None:  # no diagnostic
        ...
```

A list handed to an attribute or an item may change through it, and so may one the namespace hands
out through `globals()`:

`test_forwarded.py`:

```py
import types
import pytest

ns = types.SimpleNamespace()
pytestmark = [pytest.mark.slow]
ns.marks = pytestmark
ns.marks.append(pytest.mark.skip)

def test_forwarded(missing) -> None:  # no diagnostic
    ...
```

`test_namespace_list.py`:

```py
import pytest

pytestmark = [pytest.mark.slow]
globals()["pytestmark"].append(pytest.mark.skip)

def test_through_globals(missing) -> None:  # no diagnostic
    ...
```

A decorator that is not a mark is followed to its source: one whose body may apply a mark that may
skip, or one with no source but a stub, may skip, while a `functools.wraps` wrapper does not. So do
a mark applied to a test's binding and a `pytestmark` written to it:

`decorators.pyi`:

```pyi
from typing import Callable, TypeVar

F = TypeVar("F", bound=Callable[..., object])

def from_stub(f: F) -> F: ...
```

`test_decorators.py`:

```py
import functools
import os
from typing import Callable, TypeVar
import pytest
from decorators import from_stub

F = TypeVar("F", bound=Callable[..., object])

def requires_db(f: F) -> F:
    return pytest.mark.skipif(os.environ.get("DB") is None, reason="no db")(f)

@requires_db
def test_skipping_decorator(missing) -> None:  # no diagnostic
    ...
def requires(name: str) -> Callable[[F], F]:
    def decorate(f: F) -> F:
        return pytest.mark.skipif(os.environ.get(name) is None, reason=name)(f)
    return decorate

@requires("NET")
def test_factory(missing) -> None:  # no diagnostic
    ...
def logged(f: F) -> F:
    @functools.wraps(f)
    def wrapper(*args: object, **kwargs: object) -> object:
        return f(*args, **kwargs)
    return wrapper  # error: [invalid-explicit-return]

@logged
def test_wrapped(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
@from_stub
def test_stub_only(missing) -> None:  # no diagnostic
    ...

class TestApplied:
    def test_applied(self, missing) -> None:  # no diagnostic
        ...

TestApplied = pytest.mark.skip(TestApplied)

def test_written(missing) -> None:  # no diagnostic
    ...

test_written.pytestmark = [pytest.mark.skip]  # error: [missing-attribute]
```

A decorator's body is read for what it gives the function it is handed and what it returns, through
any name that may hold either: a wrapper it marks, a parameter it rebinds or reaches through
`*args`, and a function it hands that to. A use that is not read but may write the function's
attributes, as `vars(f)[...] = ...` may, may give it any mark. `functools.partial` calls the
function it wraps:

`test_decorator_bodies.py`:

```py
import functools
from typing import Callable, TypeVar
import pytest

F = TypeVar("F", bound=Callable[..., object])

def marks_wrapper(f: F) -> F:
    @functools.wraps(f)
    def wrapper(*args: object, **kwargs: object) -> object:
        return f(*args, **kwargs)
    wrapper.pytestmark = [pytest.mark.skip]  # error: [missing-attribute]
    return wrapper  # error: [invalid-explicit-return]

@marks_wrapper
def test_marked_wrapper(missing) -> None:  # no diagnostic
    ...
def decorates_wrapper(f: F) -> F:
    @functools.wraps(f)
    @pytest.mark.skip
    def wrapper(*args: object, **kwargs: object) -> object:
        return f(*args, **kwargs)
    return wrapper  # error: [invalid-explicit-return]

@decorates_wrapper
def test_decorated_wrapper(missing) -> None:  # no diagnostic
    ...
def rebinds(f: F) -> F:
    g = f
    return pytest.mark.skip(g)

@rebinds
def test_rebound_parameter(missing) -> None:  # no diagnostic
    ...
def variadic(*args: F) -> F:
    return pytest.mark.skip(args[0])

@variadic
def test_variadic(missing) -> None:  # no diagnostic
    ...
def through_vars(f: F) -> F:
    vars(f)["pytestmark"] = [pytest.mark.skip]
    return f

@through_vars
def test_through_vars(missing) -> None:  # no diagnostic
    ...
def apply_skip(f: F, reason: str) -> F:
    return pytest.mark.skip(reason=reason)(f)

@functools.partial(apply_skip, reason="r")
def test_partial(missing) -> None:  # no diagnostic
    ...
def skip_with(reason: str) -> Callable[[F], F]:
    def decorate(f: F) -> F:
        return pytest.mark.skip(reason=reason)(f)
    return decorate

def through_factory(f: F) -> F:
    return skip_with("r")(f)

@through_factory
def test_through_factory(missing) -> None:  # no diagnostic
    ...
def plain(f: F) -> F:
    @functools.wraps(f)
    def wrapper(*args: object, **kwargs: object) -> object:
        return f(*args, **kwargs)
    return wrapper  # error: [invalid-explicit-return]

@plain
def test_plain(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

A module gives a test marks after binding it through any name that may hold it, and a call of a
statement of its own, which is not read, may give what it is handed any. A method of the project
called on an instance gives what its body gives:

`test_marked_later.py`:

```py
import pytest

def test_alias(missing) -> None:  # no diagnostic
    ...

alias = test_alias
alias.pytestmark = [pytest.mark.skip]  # error: [missing-attribute]

def test_setattr(missing) -> None:  # no diagnostic
    ...

setattr(test_setattr, "pytestmark", [pytest.mark.skip])

def test_stored(missing) -> None:  # no diagnostic
    ...

pytest.mark.skip(test_stored)

def test_looped(missing) -> None:  # no diagnostic
    ...

for each in [test_looped]:
    each.pytestmark = [pytest.mark.skip]  # error: [missing-attribute]

def test_unmarked(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...

class TestCalled:
    def helper(self) -> int:
        return 1

    def test_called(self, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        ...

value = TestCalled().helper()
```

### Code that runs as a module is imported

A call of `pytest.skip`, `pytest.importorskip`, `pytest.fail` or `pytest.exit`, a `raise`, or an
import of a module of the project whose own import may skip, that importing a module may run skips
or stops every test it holds, wherever in an expression it is: in a comprehension, a class keyword,
a default or, below python 3.14, an annotation. One a `conftest.py` makes skips the directory it
applies to. The callee is read through what its names resolve to, so a method of that name is no
skip, and what may run is read as it is at runtime, so a call in a branch for python 2 is none,
while one under `not TYPE_CHECKING` is. pytest 9 binds `skip` to an instance of a class of its own:

```toml
[environment]
python = "/.venv"
python-version = "3.13"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark import param as param
from _pytest.mark.structures import MarkDecorator as MarkDecorator, MarkGenerator as MarkGenerator
from _pytest.outcomes import exit as exit, fail as fail, importorskip as importorskip, skip as skip

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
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

`/.venv/<path-to-site-packages>/_pytest/outcomes.pyi`:

```pyi
from typing import Any, NoReturn

class _Skip:
    def __call__(self, reason: str = "", *, allow_module_level: bool = False) -> NoReturn: ...

class _Fail:
    def __call__(self, reason: str = "", pytrace: bool = True) -> NoReturn: ...

class _Exit:
    def __call__(self, reason: str = "", returncode: int | None = None) -> NoReturn: ...

skip: _Skip
fail: _Fail
exit: _Exit

def importorskip(modname: str, minversion: str | None = None, reason: str | None = None) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/mark/__init__.pyi`:

```pyi
from _pytest.mark.structures import ParameterSet

def param(*values: object, marks: object = (), id: str | None = None) -> ParameterSet: ...
```

`/.venv/<path-to-site-packages>/_pytest/mark/structures.pyi`:

```pyi
from typing import Any, Callable, NamedTuple, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class ParameterSet(NamedTuple):
    values: tuple[object, ...]

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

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

`test_assigned.py`:

```py
import pytest

found: object = pytest.importorskip("missing_module")

def test_assigned(missing) -> None:  # no diagnostic
    ...
```

`test_condition.py`:

```py
import os
import pytest

if os.environ.get("X") is None:
    pytest.skip("no x", allow_module_level=True)

def test_condition(missing) -> None:  # no diagnostic
    ...
```

`test_runtime.py`:

```py
from typing import TYPE_CHECKING
import pytest

if not TYPE_CHECKING:
    pytest.importorskip("missing_module")

def test_runtime(missing) -> None:  # no diagnostic
    ...
```

`test_comprehension.py`:

```py
import pytest

[pytest.importorskip(name) for name in ["missing_module"]]

def test_comprehension(missing) -> None:  # no diagnostic
    ...
```

`test_keyword.py`:

```py
import pytest

class Base:
    def __init_subclass__(cls, **kwargs: object) -> None: ...

class Configured(Base, backend=pytest.importorskip("missing_module")): ...

def test_keyword(missing) -> None:  # no diagnostic
    ...
```

`test_default.py`:

```py
import pytest

handler = lambda backend=pytest.importorskip("missing_module"): backend

def test_default(missing) -> None:  # no diagnostic
    ...
```

`test_raise.py`:

```py
import os

if os.environ.get("X") is None:
    raise ImportError("no x")

def test_raise(missing) -> None:  # no diagnostic
    ...
```

`backend.py`:

```py
import pytest

pytest.importorskip("missing_module")
```

`test_imports.py`:

```py
import backend

def test_imports(missing) -> None:  # no diagnostic
    ...
```

`test_never.py`:

```py
import sys
import pytest

if sys.version_info < (3, 0):
    pytest.skip("python 2", allow_module_level=True)

def test_never(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

`test_method.py`:

```py
class Reader:
    def skip(self) -> None: ...

Reader().skip()

def test_method(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

The annotations of a generic function are evaluated where it is defined too:

`test_generic_annotation.py`:

```py
import pytest

def helper[T](x: T) -> pytest.skip("generic", allow_module_level=True): ...  # error: [invalid-type-form]
def test_generic_annotation(missing) -> None:  # no diagnostic
    ...
```

Importing a module imports the packages it is in first, and pytest imports those of a test module
before it. A call of `importlib.import_module` or `__import__` given a literal name is an import:

`helpers/__init__.py`:

```py
import pytest

pytest.skip("no helpers", allow_module_level=True)
```

`helpers/sub.py`:

```py
X = 1
```

`test_package.py`:

```py
import helpers.sub

def test_package(missing) -> None:  # no diagnostic
    ...
```

`own/__init__.py`:

```py
import pytest

pytest.skip("whole package", allow_module_level=True)
```

`own/test_own.py`:

```py
def test_own(missing) -> None:  # no diagnostic
    ...
```

`test_import_module.py`:

```py
import importlib

loaded = importlib.import_module("backend")

def test_import_module(missing) -> None:  # no diagnostic
    ...
```

`test_dunder_import.py`:

```py
loaded = __import__("backend")

def test_dunder_import(missing) -> None:  # no diagnostic
    ...
```

`skipped/conftest.py`:

```py
import pytest

pytest.importorskip("missing_module")
```

`skipped/test_under.py`:

```py
def test_under(missing) -> None:  # no diagnostic
    ...
```

A call that never returns ends the module's import, so pytest collects none of its tests. A test
written before one is typed as a test all the same: whether a call returns is read off the function
it calls, and that is not asked where the test is written:

`stopping/conftest.py`:

```py
import pytest

@pytest.fixture
def number() -> int:
    return 1
```

`stopping/test_typed_before.py`:

```py
from typing import NoReturn

def stop() -> NoReturn:
    raise SystemExit

def test_before(number, missing) -> None:  # no diagnostic
    reveal_type(number)  # revealed: int

stop()
```

A fixture written before such a call is the module's fixture all the same:

`stopping/test_fixture_before.py`:

```py
from typing import NoReturn
import pytest

def stop() -> NoReturn:
    raise SystemExit

@pytest.fixture
def local() -> str:
    return ""

def test_local(local) -> None:
    reveal_type(local)  # revealed: str

stop()
```

### `pytest.skip` as a function

pytest before 9 binds `skip` to a function, which is read too:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark import param as param
from _pytest.mark.structures import MarkDecorator as MarkDecorator, MarkGenerator as MarkGenerator
from _pytest.outcomes import exit as exit, fail as fail, importorskip as importorskip, skip as skip

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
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

`/.venv/<path-to-site-packages>/_pytest/outcomes.pyi`:

```pyi
from typing import Any, NoReturn

def skip(reason: str = "", *, allow_module_level: bool = False) -> NoReturn: ...
def fail(reason: str = "", pytrace: bool = True) -> NoReturn: ...
def exit(reason: str = "", returncode: int | None = None) -> NoReturn: ...
def importorskip(modname: str, minversion: str | None = None, reason: str | None = None) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/mark/__init__.pyi`:

```pyi
from _pytest.mark.structures import ParameterSet

def param(*values: object, marks: object = (), id: str | None = None) -> ParameterSet: ...
```

`/.venv/<path-to-site-packages>/_pytest/mark/structures.pyi`:

```pyi
from typing import Any, Callable, NamedTuple, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class ParameterSet(NamedTuple):
    values: tuple[object, ...]

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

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

`test_function_skip.py`:

```py
import os
import pytest

if os.environ.get("X") is None:
    pytest.skip("no x", allow_module_level=True)

def test_function_skip(missing) -> None:  # no diagnostic
    ...
```

### What deselects or skips a test as pytest collects or runs it

`-m` in `addopts`, written alone or among other short options, deselects the tests whose marks its
expression does not match, and one of whitespace alone deselects every test. `--deselect` deselects
the tests whose node ids start with what it gives. `-k` matches names and marks in ways that are not
read. A collection hook of a `conftest.py` whose body may mark, deselect or remove the tests it sees
has them collected only maybe, while one that changes nothing does not. A fixture, or a hook that
runs as a test is set up, may call `pytest.skip`, but what follows a call that may raise is still
checked, so a request no fixture answers is reported:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark import param as param
from _pytest.mark.structures import MarkDecorator as MarkDecorator, MarkGenerator as MarkGenerator
from _pytest.outcomes import exit as exit, fail as fail, importorskip as importorskip, skip as skip

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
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

`/.venv/<path-to-site-packages>/_pytest/outcomes.pyi`:

```pyi
from typing import Any, NoReturn

class _Skip:
    def __call__(self, reason: str = "", *, allow_module_level: bool = False) -> NoReturn: ...

class _Fail:
    def __call__(self, reason: str = "", pytrace: bool = True) -> NoReturn: ...

class _Exit:
    def __call__(self, reason: str = "", returncode: int | None = None) -> NoReturn: ...

skip: _Skip
fail: _Fail
exit: _Exit

def importorskip(modname: str, minversion: str | None = None, reason: str | None = None) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/mark/__init__.pyi`:

```pyi
from _pytest.mark.structures import ParameterSet

def param(*values: object, marks: object = (), id: str | None = None) -> ParameterSet: ...
```

`/.venv/<path-to-site-packages>/_pytest/mark/structures.pyi`:

```pyi
from typing import Any, Callable, NamedTuple, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class ParameterSet(NamedTuple):
    values: tuple[object, ...]

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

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

`marked/pytest.ini`:

```text
[pytest]
addopts = -qm "not slow"
```

`marked/test_marked.py`:

```py
import pytest

@pytest.mark.slow
def test_slow(missing) -> None:  # no diagnostic
    ...
def test_fast(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

The marks `-m` matches are every mark the test is given, those a decorator's body, a written
`pytestmark` or a rebinding give included:

`marked/test_given.py`:

```py
import pytest

def slow(f):
    return pytest.mark.slow(f)

@slow
def test_decorated(missing) -> None:  # no diagnostic
    ...
def test_written(missing) -> None:  # no diagnostic
    ...

test_written.pytestmark = [pytest.mark.slow]  # error: [missing-attribute]

class TestRebound:
    def test_rebound(self, missing) -> None:  # no diagnostic
        ...

TestRebound = pytest.mark.slow(TestRebound)
```

`blank/pytest.ini`:

```text
[pytest]
addopts = -m " "
```

`blank/test_blank.py`:

```py
def test_blank(missing) -> None:  # no diagnostic
    ...
```

`keyword/pytest.ini`:

```text
[pytest]
addopts = -k fast
```

`keyword/test_keyword.py`:

```py
def test_fast(missing) -> None:  # no diagnostic
    ...
```

`deselected/pytest.ini`:

```text
[pytest]
addopts = --deselect test_d
```

`deselected/test_dropped.py`:

```py
def test_dropped(missing) -> None:  # no diagnostic
    ...
```

`deselected/test_kept.py`:

```py
def test_kept(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

`inert/conftest.py`:

```py
def pytest_collection_modifyitems(config, items):
    print(len("collected"))

def pytest_runtest_setup(item):
    pass
```

`inert/test_inert.py`:

```py
import pytest

@pytest.fixture
def needs_gpu() -> None:
    pytest.skip("no gpu")

def test_inert(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
def test_gpu(needs_gpu, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

### A collection hook that marks the tests

pytest runs the `pytest_collection_modifyitems` hook of every `conftest.py` the session loads,
whatever directory the tests are in, so one that may mark or remove tests leaves every test's
missing fixtures unreported, a sibling directory's too:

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

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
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

`hooked/conftest.py`:

```py
import pytest

def pytest_collection_modifyitems(config, items):
    for item in items:
        item.add_marker(pytest.mark.skip)
```

`hooked/test_hooked.py`:

```py
def test_hooked(missing) -> None:  # no diagnostic
    ...
```

`sibling/test_sibling.py`:

```py
def test_sibling(missing) -> None:  # no diagnostic
    ...
```

### A collection hook that only reorders the tests

A hook that sorts or shuffles the tests keeps every one, so their missing fixtures are reported. The
parameters it leaves unannotated hold what pytest's specification of the hook says:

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

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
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

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from typing import Any

def pytest_collection_modifyitems(session: Any, config: Any, items: list[Any]) -> None: ...
```

`conftest.py`:

```py
import random

def by_name(item):
    return item.name

def names(item):
    yield item.name

def by_first_name(item, default=""):
    return next(names(item), default)

def pytest_collection_modifyitems(config, items):
    items.sort(key=by_name)
    items.sort(key=by_first_name)
    items.reverse()
    random.shuffle(items)
    items[:] = sorted(items, key=lambda item: item.name)
```

`test_reordered.py`:

```py
def test_reordered(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

### A collection hook whose sort key marks the tests

What a sort calls with each test is read too, and a key that may mark the test leaves it unreported:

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

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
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

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from typing import Any

def pytest_collection_modifyitems(session: Any, config: Any, items: list[Any]) -> None: ...
```

`conftest.py`:

```py
def skipping_key(item):
    item.add_marker("skip")
    return item.name

def pytest_collection_modifyitems(config, items):
    items.sort(key=skipping_key)
```

`test_keyed.py`:

```py
def test_keyed(missing) -> None:  # no diagnostic
    ...
```

### Collection hooks of a test's path

The `conftest.py` files that apply to a test, and the plugins of its session, see it as it is
collected through `pytest_collectstart`, `pytest_make_collect_report`, `pytest_collectreport` and
`pytest_itemcollected`. One whose body may mark the test or change what is collected has it
collected only maybe, and so does a `pytest_make_collect_report` that may return a report in place
of pytest's:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from pluggy import HookimplMarker
from _pytest.fixtures import fixture as fixture

hookimpl: HookimplMarker
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

class HookimplMarker:
    @overload
    def __call__(self, function: F, *, hookwrapper: bool = False, specname: str | None = None) -> F: ...
    @overload
    def __call__(self, function: None = None, *, hookwrapper: bool = False, specname: str | None = None) -> Callable[[F], F]: ...

class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    option: argparse.Namespace
    pluginmanager: PytestPluginManager
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable

def fixture(function: Callable[..., Any]) -> Any: ...
```

`started/conftest.py`:

```py
def pytest_collectstart(collector):
    collector.add_marker("skip")
```

`started/test_started.py`:

```py
def test_started(missing) -> None:  # no diagnostic
    ...
```

`made/conftest.py`:

```py
def pytest_make_collect_report(collector):
    return object()
```

`made/test_made.py`:

```py
def test_made(missing) -> None:  # no diagnostic
    ...
```

`reported/conftest.py`:

```py
def pytest_collectreport(report):
    report.result.clear()
```

`reported/test_reported.py`:

```py
def test_reported(missing) -> None:  # no diagnostic
    ...
```

`collected/conftest.py`:

```py
def pytest_itemcollected(item):
    item.add_marker("skip")
```

`collected/test_collected.py`:

```py
def test_collected(missing) -> None:  # no diagnostic
    ...
```

`inert/conftest.py`:

```py
def pytest_collectstart(collector):
    print(len("started"))

def pytest_make_collect_report(collector):
    return None
```

`inert/test_inert.py`:

```py
def test_inert(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

A hook that keeps what it sees in a list of its module's own changes only that list. A list another
hook of the module may have bound to what pytest collects may be that:

`recorded/conftest.py`:

```py
failures = []

def pytest_collectreport(report):
    if report.failed:
        failures.append(report)
```

`recorded/test_recorded.py`:

```py
def test_recorded(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

`shared/conftest.py`:

```py
results = []

def pytest_make_collect_report(collector):
    global results
    results = collector.session.items
    return None

def pytest_collectreport(report):
    results.clear()
```

`shared/test_shared.py`:

```py
def test_shared(missing) -> None:  # no diagnostic
    ...
```

### pytest-django's tag hooks mark only the tests of a django test class

pytest-django's `pytest_collectstart` and `pytest_itemcollected` hooks give a test a mark for each
tag `django.test.tag` gave its class or method, when the class derives from
`django.test.SimpleTestCase`. The tags are runtime data, so a test of such a class may get any mark,
`skip` among them, and its missing fixtures are not reported. A class whose bases are not known may
derive from `SimpleTestCase` too, while every other test keeps its missing fixtures reported:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from pluggy import HookimplMarker
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

hookimpl: HookimplMarker
mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

class HookimplMarker:
    @overload
    def __call__(self, function: F, *, hookwrapper: bool = False, specname: str | None = None) -> F: ...
    @overload
    def __call__(self, function: None = None, *, hookwrapper: bool = False, specname: str | None = None) -> Callable[[F], F]: ...

class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    option: argparse.Namespace
    pluginmanager: PytestPluginManager
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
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
from typing import Any, Callable

def fixture(function: Callable[..., Any]) -> Any: ...
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/test/__init__.pyi`:

```pyi
class SimpleTestCase: ...
```

`/.venv/<path-to-site-packages>/untyped/__init__.pyi`:

```pyi
from typing import Any

Base: Any
```

`/.venv/<path-to-site-packages>/pytest_django/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/pytest_django/plugin.py`:

```py
def pytest_collectstart(collector):
    for tag in getattr(collector.obj, "tags", ()):
        collector.add_marker(tag)

def pytest_itemcollected(item):
    for tag in getattr(item.obj, "tags", ()):
        item.add_marker(tag)
```

`/.venv/<path-to-site-packages>/pytest_django-4.14.0.dist-info/entry_points.txt`:

```text
[pytest11]
django = pytest_django.plugin
```

`test_django.py`:

```py
import untyped
from django.test import SimpleTestCase

def test_function(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...

class TestPlain:
    def test_method(self, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        ...

class TestDjango(SimpleTestCase):
    def test_method(self, missing) -> None:  # no diagnostic
        ...

class TestUntyped(untyped.Base):
    def test_method(self, missing) -> None:  # no diagnostic
        ...
```

### Another plugin's tag hooks under pytest-django's name mark any test

pytest-django's plugin is recognised by the module pytest loads, not by the name of its entry point,
so another plugin's hooks are read as any other plugin's:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from pluggy import HookimplMarker
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

hookimpl: HookimplMarker
mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

class HookimplMarker:
    @overload
    def __call__(self, function: F, *, hookwrapper: bool = False, specname: str | None = None) -> F: ...
    @overload
    def __call__(self, function: None = None, *, hookwrapper: bool = False, specname: str | None = None) -> Callable[[F], F]: ...

class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    option: argparse.Namespace
    pluginmanager: PytestPluginManager
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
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
from typing import Any, Callable

def fixture(function: Callable[..., Any]) -> Any: ...
```

`/.venv/<path-to-site-packages>/hooks/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/hooks/pytest_plugin.py`:

```py
def pytest_itemcollected(item):
    for tag in getattr(item.obj, "tags", ()):
        item.add_marker(tag)
```

`/.venv/<path-to-site-packages>/hooks-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
django = hooks.pytest_plugin
```

`test_django.py`:

```py
def test_function(missing) -> None:  # no diagnostic
    ...
```

### A collection hook registered under another name

pytest registers a function a `hookimpl(specname=...)` decorator marks under the hook it names, when
its own name starts with `pytest_`:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from pluggy import HookimplMarker
from _pytest.fixtures import fixture as fixture

hookimpl: HookimplMarker
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

class HookimplMarker:
    @overload
    def __call__(self, function: F, *, hookwrapper: bool = False, specname: str | None = None) -> F: ...
    @overload
    def __call__(self, function: None = None, *, hookwrapper: bool = False, specname: str | None = None) -> Callable[[F], F]: ...

class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    option: argparse.Namespace
    pluginmanager: PytestPluginManager
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable

def fixture(function: Callable[..., Any]) -> Any: ...
```

`conftest.py`:

```py
import pytest

@pytest.hookimpl(specname="pytest_collection_modifyitems")
def pytest_drop_everything(items):
    items.clear()
```

`test_renamed.py`:

```py
def test_renamed(missing) -> None:  # no diagnostic
    ...
```

### A function pytest does not register as a hook

pytest registers no function whose name does not start with `pytest_` as a hook, whatever its marker
names:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from pluggy import HookimplMarker
from _pytest.fixtures import fixture as fixture

hookimpl: HookimplMarker
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

class HookimplMarker:
    @overload
    def __call__(self, function: F, *, hookwrapper: bool = False, specname: str | None = None) -> F: ...
    @overload
    def __call__(self, function: None = None, *, hookwrapper: bool = False, specname: str | None = None) -> Callable[[F], F]: ...

class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    option: argparse.Namespace
    pluginmanager: PytestPluginManager
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable

def fixture(function: Callable[..., Any]) -> Any: ...
```

`conftest.py`:

```py
import pytest

@pytest.hookimpl(specname="pytest_collection_modifyitems")
def drop_everything(items):
    items.clear()
```

`test_unregistered.py`:

```py
def test_unregistered(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

### A collection hook that empties the session

A `pytest_collection` may change the tests the session runs. Returning a value alone only has the
process it runs in leave collecting to it, as pytest-xdist's has its workers collect:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from pluggy import HookimplMarker
from _pytest.fixtures import fixture as fixture

hookimpl: HookimplMarker
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

class HookimplMarker:
    @overload
    def __call__(self, function: F, *, hookwrapper: bool = False, specname: str | None = None) -> F: ...
    @overload
    def __call__(self, function: None = None, *, hookwrapper: bool = False, specname: str | None = None) -> Callable[[F], F]: ...

class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    option: argparse.Namespace
    pluginmanager: PytestPluginManager
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable

def fixture(function: Callable[..., Any]) -> Any: ...
```

`conftest.py`:

```py
def pytest_collection(session):
    session.items = []
    return True
```

`test_replaced.py`:

```py
def test_replaced(missing) -> None:  # no diagnostic
    ...
```

### A hook that changes the tests once they are collected

`pytest_collection_finish` sees the tests pytest has collected, and may change which it runs:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from pluggy import HookimplMarker
from _pytest.fixtures import fixture as fixture

hookimpl: HookimplMarker
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

class HookimplMarker:
    @overload
    def __call__(self, function: F, *, hookwrapper: bool = False, specname: str | None = None) -> F: ...
    @overload
    def __call__(self, function: None = None, *, hookwrapper: bool = False, specname: str | None = None) -> Callable[[F], F]: ...

class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    option: argparse.Namespace
    pluginmanager: PytestPluginManager
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable

def fixture(function: Callable[..., Any]) -> Any: ...
```

`conftest.py`:

```py
def pytest_collection_finish(session):
    session.items[:] = [item for item in session.items if "keep" in item.name]
```

`test_finished.py`:

```py
def test_dropped(missing) -> None:  # no diagnostic
    ...
```

### Well-known plugins' collection hooks keep every test

The collection hooks of some well-known plugins are known to keep every test they see, and to mark
none: anyio's `pytest_collection_finish` replaces an `anyio`-marked coroutine test with a copy for
each backend, which uses the test's fixtures and anyio's `anyio_backend`. pytest-randomly's
`pytest_collection_modifyitems` shuffles the tests, and the report pytest-html registers, as one of
its two kinds, records what it sees:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from pluggy import HookimplMarker
from _pytest.fixtures import fixture as fixture

hookimpl: HookimplMarker
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

class HookimplMarker:
    @overload
    def __call__(self, function: F, *, hookwrapper: bool = False, specname: str | None = None) -> F: ...
    @overload
    def __call__(self, function: None = None, *, hookwrapper: bool = False, specname: str | None = None) -> Callable[[F], F]: ...

class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    option: argparse.Namespace
    pluginmanager: PytestPluginManager
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable

def fixture(function: Callable[..., Any]) -> Any: ...
```

`/.venv/<path-to-site-packages>/anyio/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/anyio/pytest_plugin.py`:

```py
def pytest_collection_finish(session):
    for index, item in reversed(list(enumerate(session.items))):
        session.items[index : index + 1] = [item, item]
```

`/.venv/<path-to-site-packages>/anyio-4.0.dist-info/entry_points.txt`:

```text
[pytest11]
anyio = anyio.pytest_plugin
```

`/.venv/<path-to-site-packages>/pytest_randomly/__init__.py`:

```py
def shuffled(items):
    return items[1:] + items[:1]

def pytest_collection_modifyitems(config, items):
    items[:] = shuffled(items)
```

`/.venv/<path-to-site-packages>/pytest_randomly-3.0.dist-info/entry_points.txt`:

```text
[pytest11]
randomly = pytest_randomly
```

`/.venv/<path-to-site-packages>/pytest_html/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/pytest_html/basereport.py`:

```py
class BaseReport:
    def __init__(self) -> None:
        self.collected = 0
        self.failures: list[object] = []

    def pytest_collectreport(self, report):
        if report.failed:
            self.failures.append(report)

    def pytest_collection_finish(self, session):
        self.collected = len(session.items)

class Report(BaseReport): ...
class SelfContainedReport(BaseReport): ...
```

`/.venv/<path-to-site-packages>/pytest_html/plugin.py`:

```py
from pytest_html.basereport import Report, SelfContainedReport

def pytest_configure(config):
    report = SelfContainedReport() if config.option.self_contained_html else Report()
    config.pluginmanager.register(report)
```

`/.venv/<path-to-site-packages>/pytest_html-4.0.dist-info/entry_points.txt`:

```text
[pytest11]
html = pytest_html.plugin
```

`test_kept.py`:

```py
def test_kept(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

### A plugin registered as pytest runs

A plugin a `conftest.py` registers with the plugin manager has its hooks read too, and one whose
class is not known may implement any:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from pluggy import HookimplMarker
from _pytest.fixtures import fixture as fixture

hookimpl: HookimplMarker
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

class HookimplMarker:
    @overload
    def __call__(self, function: F, *, hookwrapper: bool = False, specname: str | None = None) -> F: ...
    @overload
    def __call__(self, function: None = None, *, hookwrapper: bool = False, specname: str | None = None) -> Callable[[F], F]: ...

class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    option: argparse.Namespace
    pluginmanager: PytestPluginManager
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable

def fixture(function: Callable[..., Any]) -> Any: ...
```

`conftest.py`:

```py
class Plugin:
    def pytest_collection_modifyitems(self, items):
        items.clear()

def pytest_configure(config):
    config.pluginmanager.register(Plugin())
```

`test_registered.py`:

```py
def test_registered(missing) -> None:  # no diagnostic
    ...
```

### A collection hook of a plugin `pytest_plugins` names

A module a `conftest.py` names in `pytest_plugins` is a plugin of the session, so its collection
hooks are read as the `conftest.py`'s own are:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from pluggy import HookimplMarker
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

hookimpl: HookimplMarker
mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

class HookimplMarker:
    @overload
    def __call__(self, function: F, *, hookwrapper: bool = False, specname: str | None = None) -> F: ...
    @overload
    def __call__(self, function: None = None, *, hookwrapper: bool = False, specname: str | None = None) -> Callable[[F], F]: ...

class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    option: argparse.Namespace
    pluginmanager: PytestPluginManager
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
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
from typing import Any, Callable

def fixture(function: Callable[..., Any]) -> Any: ...
```

`conftest.py`:

```py
pytest_plugins = ["hooks"]
```

`hooks.py`:

```py
def pytest_collection_modifyitems(items):
    items.clear()
```

`test_named.py`:

```py
def test_named(missing) -> None:  # no diagnostic
    ...
```

### A collection hook wrapper

A `hookwrapper=True` hook runs around the others, and what it does after its `yield` is read as the
body of any other hook is:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from pluggy import HookimplMarker
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

hookimpl: HookimplMarker
mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

class HookimplMarker:
    @overload
    def __call__(self, function: F, *, hookwrapper: bool = False, specname: str | None = None) -> F: ...
    @overload
    def __call__(self, function: None = None, *, hookwrapper: bool = False, specname: str | None = None) -> Callable[[F], F]: ...

class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    option: argparse.Namespace
    pluginmanager: PytestPluginManager
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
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
from typing import Any, Callable

def fixture(function: Callable[..., Any]) -> Any: ...
```

`marking/conftest.py`:

```py
import pytest

@pytest.hookimpl(hookwrapper=True)
def pytest_collectstart(collector):
    yield
    collector.add_marker("skip")
```

`marking/test_marking.py`:

```py
def test_marking(missing) -> None:  # no diagnostic
    ...
```

`inert/conftest.py`:

```py
import pytest

@pytest.hookimpl(hookwrapper=True)
def pytest_collectstart(collector):
    outcome = yield
    print(outcome)
```

`inert/test_inert.py`:

```py
def test_inert(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

### A `pytest_configure` that changes the options

A `pytest_configure` that writes the options pytest selects tests by, such as `-m`'s expression, may
deselect any test, while one that only reads them deselects none:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from pluggy import HookimplMarker
from _pytest.fixtures import fixture as fixture

hookimpl: HookimplMarker
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

class HookimplMarker:
    @overload
    def __call__(self, function: F, *, hookwrapper: bool = False, specname: str | None = None) -> F: ...
    @overload
    def __call__(self, function: None = None, *, hookwrapper: bool = False, specname: str | None = None) -> Callable[[F], F]: ...

class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    option: argparse.Namespace
    pluginmanager: PytestPluginManager
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable

def fixture(function: Callable[..., Any]) -> Any: ...
```

`conftest.py`:

```py
def pytest_configure(config):
    if not config.option.markexpr:
        config.option.markexpr = "not slow"
```

`test_configured.py`:

```py
def test_configured(missing) -> None:  # no diagnostic
    ...
```

### A `pytest_configure` that writes what pytest does not select tests by

pytest's own collection reads only the attributes its `Config` has and a few of its options. An
attribute a plugin gives the configuration, or an option a plugin adds, changes no test pytest
selects; a hook that acts on one is read itself:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from pluggy import HookimplMarker
from _pytest.fixtures import fixture as fixture

hookimpl: HookimplMarker
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

class HookimplMarker:
    @overload
    def __call__(self, function: F, *, hookwrapper: bool = False, specname: str | None = None) -> F: ...
    @overload
    def __call__(self, function: None = None, *, hookwrapper: bool = False, specname: str | None = None) -> Callable[[F], F]: ...

class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    option: argparse.Namespace
    pluginmanager: PytestPluginManager
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable

def fixture(function: Callable[..., Any]) -> Any: ...
```

`conftest.py`:

```py
def pytest_configure(config):
    setattr(config, "_started", True)
    config.option.randomly_seed = 1
```

`test_configured.py`:

```py
def test_configured(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

### A `pytest_configure` that replaces the options

Replacing an attribute `Config` has, such as `option`, may change any option:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from pluggy import HookimplMarker
from _pytest.fixtures import fixture as fixture

hookimpl: HookimplMarker
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

class HookimplMarker:
    @overload
    def __call__(self, function: F, *, hookwrapper: bool = False, specname: str | None = None) -> F: ...
    @overload
    def __call__(self, function: None = None, *, hookwrapper: bool = False, specname: str | None = None) -> Callable[[F], F]: ...

class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    option: argparse.Namespace
    pluginmanager: PytestPluginManager
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable

def fixture(function: Callable[..., Any]) -> Any: ...
```

`conftest.py`:

```py
import argparse

def pytest_configure(config):
    config.option = argparse.Namespace()
```

`test_configured.py`:

```py
def test_configured(missing) -> None:  # no diagnostic
    ...
```

### A `pytest_configure` that only reads the options

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from pluggy import HookimplMarker
from _pytest.fixtures import fixture as fixture

hookimpl: HookimplMarker
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

class HookimplMarker:
    @overload
    def __call__(self, function: F, *, hookwrapper: bool = False, specname: str | None = None) -> F: ...
    @overload
    def __call__(self, function: None = None, *, hookwrapper: bool = False, specname: str | None = None) -> Callable[[F], F]: ...

class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    option: argparse.Namespace
    pluginmanager: PytestPluginManager
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable

def fixture(function: Callable[..., Any]) -> Any: ...
```

An installed package is read by its source, which is what runs, rather than by the stub a stub
package gives it:

`/.venv/<path-to-site-packages>/framework/__init__.py`:

```py
def setup() -> None:
    print("set up")
```

`/.venv/<path-to-site-packages>/framework-stubs/__init__.pyi`:

```pyi
def setup() -> None: ...
```

`conftest.py`:

```py
import framework

def pytest_configure(config):
    print(config.option.markexpr)
    framework.setup()
```

`test_read.py`:

```py
def test_read(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

### pytest-asyncio does not run an asynchronous generator test

pytest-asyncio's `pytest_pycollect_makeitem` hook wrapper replaces the item of an asynchronous
generator test that has an `asyncio` mark, which its auto mode gives every such test, with one that
has an `xfail(run=False)` mark, so pytest neither runs the test nor sets its fixtures up. In its
default strict mode a test with no `asyncio` mark keeps its item:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from pluggy import HookimplMarker
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

hookimpl: HookimplMarker
mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

class HookimplMarker:
    @overload
    def __call__(self, function: F, *, hookwrapper: bool = False, specname: str | None = None) -> F: ...
    @overload
    def __call__(self, function: None = None, *, hookwrapper: bool = False, specname: str | None = None) -> Callable[[F], F]: ...

class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    option: argparse.Namespace
    pluginmanager: PytestPluginManager
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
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
from typing import Any, Callable

def fixture(function: Callable[..., Any]) -> Any: ...
```

`/.venv/<path-to-site-packages>/pytest_asyncio/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/pytest_asyncio/plugin.py`:

```py
import pytest

@pytest.hookimpl(specname="pytest_pycollect_makeitem", hookwrapper=True)
def pytest_pycollect_makeitem_convert_async_functions_to_subclass(collector, name, obj):
    result = yield
    result.force_result(object())
```

`/.venv/<path-to-site-packages>/pytest_asyncio-1.5.0.dist-info/entry_points.txt`:

```text
[pytest11]
asyncio = pytest_asyncio.plugin
```

`test_generators.py`:

```py
import pytest

@pytest.mark.asyncio
async def test_marked(missing):  # no diagnostic
    yield

async def test_unmarked(missing):  # error: [unknown-fixture] "No fixture named `missing` is defined"
    yield

@pytest.mark.asyncio
async def test_coroutine(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

### A test module outside `testpaths`

Run from the directory of its configuration file, pytest looks only in `testpaths`, so a test
declared outside them is collected only where a module in them holds it. Its body is typed where it
is written, which pytest reads as no test module, so a fixture only the module that holds it
declares leaves the parameter unknown:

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

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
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
testpaths = ["tests"]
```

`tests/test_impl.py`:

```py
import pytest
from shared.test_suite import TestSuite

@pytest.fixture
def impl() -> str:
    return "s"
```

`shared/__init__.py`:

```py
```

`shared/test_suite.py`:

```py
from typing import reveal_type

class TestSuite:
    def test_impl(self, impl) -> None:
        reveal_type(impl)  # revealed: impl@test_impl
```

A first-party root below the configuration's directory, as a `src` layout has, is looked in only
where `testpaths` reaches it:

`src/pkg/__init__.py`:

```py
```

`src/pkg/test_internal.py`:

```py
def test_internal(missing) -> None:  # no diagnostic
    ...
```

### What a run looks in

pytest looks in what each `glob` pattern of `testpaths` matches and in each file it names, and the
paths `addopts` gives take the place of `testpaths`, a node id naming only the tests whose ids start
with it. An argument that may be the value of an option no plugin declares readably, and names no
path, is the option's. An `-o` of `addopts` overrides `testpaths` or `norecursedirs` from pytest 9.2
only, so a test only one of the values looks in is collected only maybe:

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

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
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

`globbed/pytest.ini`:

```text
[pytest]
testpaths = uni*
```

`globbed/unit/test_globbed.py`:

```py
def test_globbed(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

`globbed/other/test_unmatched.py`:

```py
def test_unmatched(missing) -> None:  # no diagnostic
    ...
```

`filed/pytest.ini`:

```text
[pytest]
testpaths = unit/test_named.py
```

`filed/unit/test_named.py`:

```py
def test_named(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

`filed/unit/test_sibling.py`:

```py
def test_sibling(missing) -> None:  # no diagnostic
    ...
```

`overridden/pytest.ini`:

```text
[pytest]
addopts = -o testpaths=unit
```

`overridden/unit/test_kept.py`:

```py
def test_kept(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

`overridden/other/test_maybe.py`:

```py
def test_maybe(missing) -> None:  # no diagnostic
    ...
```

`unrecursed/pytest.ini`:

```text
[pytest]
addopts = -o norecursedirs=unit
```

`unrecursed/unit/test_skipped_over.py`:

```py
def test_skipped_over(missing) -> None:  # no diagnostic
    ...
```

`unrecursed/other/test_walked.py`:

```py
def test_walked(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

`given/pytest.ini`:

```text
[pytest]
addopts = unit
```

`given/unit/test_given.py`:

```py
def test_given(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

`given/other/test_not_given.py`:

```py
def test_not_given(missing) -> None:  # no diagnostic
    ...
```

`node/pytest.ini`:

```text
[pytest]
addopts = unit/test_node.py::test_named
```

`node/unit/test_node.py`:

```py
def test_named(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
def test_unnamed(missing) -> None:  # no diagnostic
    ...
```

`valued/pytest.ini`:

```text
[pytest]
addopts = --numprocesses auto
```

`valued/test_valued.py`:

```py
def test_valued(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

An option a plugin declares in its `pytest_addoption` takes as many values as its `action` and
`nargs` say, so what follows it is read as that option's values or as paths, whatever the paths
name:

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
class OptionGroup:
    def addoption(self, *opts: str, **attrs: object) -> None: ...

class Parser:
    def getgroup(self, name: str) -> OptionGroup:
        return OptionGroup()

    def addoption(self, *opts: str, **attrs: object) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config.argparsing import Parser

def pytest_addoption(parser: Parser) -> None: ...
```

`/.venv/<path-to-site-packages>/sources_plugin.py`:

```py
def pytest_addoption(parser):
    group = parser.getgroup("sources")
    group.addoption("--source", action="append", nargs="?")
    group.addoption("--sources", nargs="+")
    parser.addoption("--report", action="store_true")
```

`/.venv/<path-to-site-packages>/sources_plugin-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
sources = sources_plugin
```

`declared/pytest.ini`:

```text
[pytest]
addopts = --source src
```

`declared/src/module.py`:

```py
```

`declared/tests/test_declared.py`:

```py
def test_declared(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

`listed/pytest.ini`:

```text
[pytest]
addopts = --sources src unit
```

`listed/src/module.py`:

```py
```

`listed/unit/module.py`:

```py
```

`listed/tests/test_listed.py`:

```py
def test_listed(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

`flagged/pytest.ini`:

```text
[pytest]
addopts = --report unit
```

`flagged/unit/test_flagged.py`:

```py
def test_flagged(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

`flagged/other/test_not_given.py`:

```py
def test_not_given(missing) -> None:  # no diagnostic
    ...
```

## What a project fixture provides

pytest passes on what a fixture's function returns, or for a generator function, what it first
yields. So a fixture that returns an iterator provides the iterator. A decorator below the fixture's
decides what the fixture calls, so it is applied, as pytest applies it, and the fixture provides
what calling the result gives: a `@contextmanager` gives a context manager, which pytest does not
enter.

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
    reveal_type(decorated)  # revealed: _GeneratorContextManager[int, None, None, Unknown, Unknown, Unknown]

class TestMethods:
    @pytest.fixture
    @contextmanager
    def decorated_method(self) -> Generator[int]:
        yield 1

    def test_it(self, decorated_method) -> None:
        reveal_type(decorated_method)  # revealed: _GeneratorContextManager[int, None, None, Unknown, Unknown, Unknown]
```

The type of what the decorators give doesn't say whether pytest finds a generator or coroutine
function behind it. A decorator typed `(F) -> F` returns a wrapper typed as the function it was
given, and a `functools.wraps` wrapper or a `functools.partial` is typed as an instance while pytest
unwraps it to a function. So where calling the result may give a generator or a coroutine, which
pytest would have iterated or a plugin awaited, the parameter stays untyped. So does a
`staticmethod` below the fixture's decorator at module level, which pytest calls without unwrapping:

`test_wrapped.py`:

```py
import functools
from typing import Callable, Iterator, TypeVar, cast
import pytest

F = TypeVar("F", bound=Callable[..., object])

def logged(fn: F) -> F:
    @functools.wraps(fn)
    def wrapper(*args: object, **kwargs: object) -> object:
        return fn(*args, **kwargs)

    return cast(F, wrapper)

R = TypeVar("R")

def deferred(fn: Callable[[], R]) -> functools.partial[R]:
    return functools.partial(fn)

@pytest.fixture
@logged
def logged_number() -> Iterator[int]:
    yield 1

@pytest.fixture
@logged
async def logged_coroutine() -> int:
    return 1

@pytest.fixture
@deferred
def deferred_number() -> Iterator[int]:
    yield 1

@pytest.fixture
@staticmethod
def static_number() -> Iterator[int]:
    yield 1

@pytest.fixture
@logged
def logged_text() -> str:
    return "text"

def test_it(logged_number, logged_coroutine, deferred_number, static_number, logged_text) -> None:
    reveal_type(logged_number)  # revealed: logged_number@test_it
    reveal_type(logged_coroutine)  # revealed: logged_coroutine@test_it
    reveal_type(deferred_number)  # revealed: deferred_number@test_it
    reveal_type(static_number)  # revealed: static_number@test_it
    reveal_type(logged_text)  # revealed: str
```

A fixture without a return annotation provides the type an undeclared attribute would declare if the
fixture's value were assigned to it. The value may come from elsewhere where the test runs: an
override of the fixture closer to the test, or a mark parametrizing its name. So a literal widens to
its class, `None` admits more, and a class is read as `type[...]`, while a tuple keeps its length:

`test_promoted.py`:

```py
import pytest

class Database: ...

@pytest.fixture
def region():
    return "eu"

@pytest.fixture
def nothing():
    return None

@pytest.fixture
def pair():
    return (1, "a")

@pytest.fixture
def database_class():
    return Database

def test_it(region, nothing, pair, database_class) -> None:
    reveal_type(region)  # revealed: str
    reveal_type(nothing)  # revealed: None | Unknown
    reveal_type(pair)  # revealed: tuple[int, str]
    reveal_type(database_class)  # revealed: type[Database]
```

A generator fixture without an annotation provides what it yields, promoted the same way:

`test_promoted_yield.py`:

```py
import pytest

@pytest.fixture
def connection():
    yield "sqlite://"
    print("closed")

def test_it(connection) -> None:
    reveal_type(connection)  # revealed: str
```

A number widens under the numeric model of the file the fixture is written in, as an attribute's
value does. A `.py` file reads `float` as `int | float` by default:

`test_numeric.py`:

```py
import pytest

@pytest.fixture
def ratio():
    return 1.5

def test_it(ratio) -> None:
    reveal_type(ratio)  # revealed: int | float
```

A `.by` file has no such special case:

`test_numeric_by.by`:

```by
import pytest

@pytest.fixture
def ratio():
    return 1.5

def test_it(ratio):
    reveal_type(ratio)  # revealed: float
```

A written return type is what the fixture provides, literal or not:

`test_written.py`:

```py
from typing import Literal
import pytest

@pytest.fixture
def region() -> Literal["eu"]:
    return "eu"

def test_it(region) -> None:
    reveal_type(region)  # revealed: Literal["eu"]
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
since pytest 9 it fails the test that requests one, and an earlier pytest passes the test the
coroutine or asynchronous generator the function returns. A plugin such as pytest-asyncio runs it
instead, and passes on what it awaits. With no plugin to do that, no value reaches the parameter
under pytest 9, and it is left gradual.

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

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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

@pytest.fixture
async def untyped_yielded():
    yield ""

def test_it(returned, yielded, from_conftest, untyped, untyped_yielded) -> None:
    reveal_type(returned)  # revealed: int
    reveal_type(yielded)  # revealed: str
    reveal_type(from_conftest)  # revealed: bytes
    # what an unannotated fixture awaits is promoted, as what a synchronous one returns is
    reveal_type(untyped)  # revealed: int
    reveal_type(untyped_yielded)  # revealed: str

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

### A `pytest_fixture_setup` hook leaves what a fixture provides

pytest sets every fixture up through the `pytest_fixture_setup` hook, which a `conftest.py` or a
plugin can implement too, as a hook wrapper or not. pytest passes the test the value its own
implementation caches on the fixture's definition and ignores what the hook returns, so another
implementation could change the value only by writing that cache, which is pytest's own state and is
not read. What a fixture provides is the same with the hook as without it. An implementation that
only observes the setup returns `None`, and pytest's own implementation runs after it:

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
def pytest_fixture_setup(fixturedef, request):
    print(f"setting up {fixturedef.argname}")
```

`test_observed.py`:

```py
import pytest

@pytest.fixture
def synchronous() -> int:
    return 1

def test_it(synchronous) -> None:
    reveal_type(synchronous)  # revealed: int
```

A plugin's implementation is read the same way, and leaves pytest-asyncio's hook to await its
fixtures:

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

`/.venv/<path-to-site-packages>/pytest_timing.py`:

```py
import time

started = {}

def pytest_fixture_setup(fixturedef, request):
    started[fixturedef.argname] = time.monotonic()
```

`/.venv/<path-to-site-packages>/pytest_timing-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
timing = pytest_timing
```

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
asyncio_mode = "auto"
```

`test_awaited.py`:

```py
import pytest

@pytest.fixture
async def returned() -> int:
    return 1

def test_it(returned) -> None:
    reveal_type(returned)  # revealed: int
```

### anyio's plugin beside pytest-asyncio passes what it awaits

anyio's plugin takes over an asynchronous fixture of a test whose fixtures include `anyio_backend`,
and passes what it awaits from the fixture, as pytest-asyncio does, so the fixture provides the same
value whichever of the two sets it up.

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

### anyio's plugin alone, under pytest 9

anyio awaits an asynchronous fixture only for a test whose fixtures include `anyio_backend`. pytest
9 fails any other test that requests the fixture, so what reaches a test is always what anyio
awaits:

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

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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

`/.venv/<path-to-site-packages>/anyio/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/anyio/pytest_plugin.py`:

```py
```

`/.venv/<path-to-site-packages>/anyio-4.16.0.dist-info/entry_points.txt`:

```text
[pytest11]
anyio = anyio.pytest_plugin
```

`test_anyio_alone.py`:

```py
from typing import AsyncIterator
import pytest

@pytest.fixture
async def returned() -> int:
    return 1

@pytest.fixture
async def yielded() -> AsyncIterator[str]:
    yield ""

def test_it(returned, yielded) -> None:
    reveal_type(returned)  # revealed: int
    reveal_type(yielded)  # revealed: str
```

### anyio's plugin alone, under an earlier pytest

An earlier pytest passes a test whose fixtures do not include `anyio_backend` the coroutine the
fixture returns, so the parameter is left gradual:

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

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (8, 4, 2)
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

`/.venv/<path-to-site-packages>/anyio/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/anyio/pytest_plugin.py`:

```py
```

`/.venv/<path-to-site-packages>/anyio-4.16.0.dist-info/entry_points.txt`:

```text
[pytest11]
anyio = anyio.pytest_plugin
```

`test_anyio_earlier.py`:

```py
import pytest

@pytest.fixture
async def returned() -> int:
    return 1

def test_it(returned) -> None:
    reveal_type(returned)  # revealed: returned@test_it
```

### pytest-asyncio's strict mode beside anyio's plugin, under pytest 9

In strict mode pytest-asyncio leaves a fixture `pytest.fixture` declares to the other plugins. anyio
may await it, and pytest 9 fails any test it does not, so the fixture provides what it awaits:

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

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
```

`/.venv/<path-to-site-packages>/anyio-4.16.0.dist-info/entry_points.txt`:

```text
[pytest11]
anyio = anyio.pytest_plugin
```

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
asyncio_mode = "strict"
```

`test_strict_anyio.py`:

```py
import pytest

@pytest.fixture
async def plain() -> int:
    return 1

def test_it(plain) -> None:
    reveal_type(plain)  # revealed: int
```

### A plugin registered under anyio's name is not anyio's

anyio's plugin is recognised by the module pytest loads, not by the name of its entry point. In
strict mode pytest-asyncio leaves a fixture `pytest.fixture` declares to the other plugins, and the
one registered as `anyio` here does not await it, so pytest 9 fails a test that requests it and no
value reaches the parameter:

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

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
```

`/.venv/<path-to-site-packages>/hooks/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/hooks-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
anyio = hooks
```

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
asyncio_mode = "strict"
```

`test_renamed.py`:

```py
import pytest

@pytest.fixture
async def plain() -> int:
    return 1

def test_it(plain) -> None:
    reveal_type(plain)  # revealed: plain@test_it
```

## Parametrized names are arguments, not fixtures

`@pytest.mark.parametrize` supplies a name from its value rows rather than from the fixture
registry, so a parametrized parameter is not fixture-typed even when a fixture of that name exists.

```toml
[environment]
python = "/.venv"

[rules]
# these stubs leave pytest's own plugins unread, which no test here is about
unverifiable-fixture-type = "ignore"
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

## A mark a variable holds is read through its definitions

A mark a variable holds is read off the definitions of the variable that reach the decorator, as any
other value is. `slow` is a plain mark, so the test's requests are typed and checked as usual, and
`held` passes `impl` directly. A mark held in a way that is not read may be a `parametrize` mark of
any names, so no parameter of its test is taken to ask for a fixture. From pytest 8.4, the variables
hold no fixture, as their types say:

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
from typing import Any, Callable, TypeVar

F = TypeVar("F", bound=Callable[..., Any])

class MarkDecorator:
    def __call__(self, function: F) -> F: ...

class _ParametrizeMarkDecorator(MarkDecorator):
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...  # type: ignore[override]

class MarkGenerator:
    parametrize: _ParametrizeMarkDecorator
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

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`test_held.py`:

```py
import pytest
from _pytest.mark.structures import MarkDecorator

@pytest.fixture
def impl() -> int:
    return 1

slow = pytest.mark.slow

@slow
def test_slow(impl, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    reveal_type(impl)  # revealed: int

held = pytest.mark.parametrize("impl", [b"p"])

@held
def test_held(impl, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    reveal_type(impl)  # revealed: impl@test_held

class TestMarked:
    pytestmark = slow

    def test_method(self, impl, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        reveal_type(impl)  # revealed: int

def make_mark() -> MarkDecorator:
    return pytest.mark.slow

made = make_mark()

@made
def test_made(impl, missing) -> None:  # no diagnostic
    reveal_type(impl)  # revealed: impl@test_made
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
    reveal_type(other)  # revealed: Literal[2]

@pytest.mark.parametrize("n, number", [(1, 2)], indirect="n")  # error: [dynamic-function-decorator-return]
def test_string(n, number) -> None:
    reveal_type(n)  # revealed: bytes
    reveal_type(number)  # revealed: Literal[2]

@pytest.mark.parametrize("number", [1], indirect=False)  # error: [dynamic-function-decorator-return]
def test_none(number) -> None:
    reveal_type(number)  # revealed: Literal[1]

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

## A parametrized name takes the types of its values

An unannotated parameter a `parametrize` mark passes directly takes the union of the types of the
values the mark passes it, each typed as a binding's value (see below). A row of a mark of several
names gives each name the value at its position, and `pytest.param` gives its values the same way:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import FixtureRequest as FixtureRequest
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
from typing import Any, Callable, NamedTuple, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class ParameterSet(NamedTuple):
    values: tuple[object, ...]
    marks: tuple[Any, ...]
    id: str | None

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> ParameterSet: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureRequest:
    param: Any
    def getfixturevalue(self, argname: str) -> Any: ...

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_values.py`:

```py
import pytest

@pytest.mark.parametrize("x", [1, 2, 3])
def test_ints(x) -> None:
    reveal_type(x)  # revealed: Literal[1, 2, 3]
    x = "rebound"  # ok

@pytest.mark.parametrize("x, y", [(1, "a"), (2.5, None)])
def test_rows(x, y) -> None:
    reveal_type(x)  # revealed: Literal[1] | float
    reveal_type(y)  # revealed: Literal["a"] | None

@pytest.mark.parametrize("x", [pytest.param(1, id="one"), (2, 3)])
def test_param(x) -> None:
    reveal_type(x)  # revealed: Literal[1] | tuple[Literal[2], Literal[3]]

@pytest.mark.parametrize(["a", "b"], [pytest.param(b"x", 1.5)])
def test_param_row(a, b) -> None:
    reveal_type(a)  # revealed: Literal[b"x"]
    reveal_type(b)  # revealed: float
```

A name parametrized directly shadows every fixture of its name, so the parameter takes the values'
types rather than the fixture's:

`test_shadowing.py`:

```py
import pytest

@pytest.fixture
def value() -> int:
    return 1

@pytest.mark.parametrize("value", ["a"])
def test_shadowing(value) -> None:
    reveal_type(value)  # revealed: Literal["a"]
```

The marks of the classes a test is collected under and of its module pass values too:

`test_marked.py`:

```py
import pytest

pytestmark = pytest.mark.parametrize("m", [b"m"])

@pytest.mark.parametrize("c", [1])
class TestMarked:
    pytestmark = [pytest.mark.parametrize("b", [None])]

    def test_method(self, m, c, b) -> None:
        reveal_type(m)  # revealed: Literal[b"m"]
        reveal_type(c)  # revealed: Literal[1]
        reveal_type(b)  # revealed: None
```

Value sets that are not written out as a display are the elements of the iterable pytest iterates,
so a name takes the element type of the iterable: an enum class gives its members, a call its
declared element type. For several names, pytest unpacks each element into them, so an element that
is a tuple of as many elements gives each name the type at its position:

`test_iterated.py`:

```py
import enum
import pytest

class Color(enum.Enum):
    RED = 1
    GREEN = 2

def make() -> list[int]:
    return [1]

def pairs() -> list[tuple[int, str]]:
    return [(1, "a")]

CASES = [1, 2]

@pytest.mark.parametrize("color", Color)
def test_enum(color) -> None:
    reveal_type(color)  # revealed: Color

@pytest.mark.parametrize("x", make())
def test_called(x) -> None:
    reveal_type(x)  # revealed: int

@pytest.mark.parametrize("x", [n for n in range(3)])
def test_built(x) -> None:
    reveal_type(x)  # revealed: int

@pytest.mark.parametrize("x", CASES)
def test_named(x) -> None:
    reveal_type(x)  # revealed: int

@pytest.mark.parametrize("x, y", pairs())
def test_pairs(x, y) -> None:
    reveal_type(x)  # revealed: int
    reveal_type(y)  # revealed: str
```

An element that may be a `ParameterSet`, which pytest takes apart instead, and one that cannot be
unpacked into the names precisely, leave the parameter as it was:

`test_iterated_unread.py`:

```py
import pytest

def rows() -> list[list[int]]:
    return [[1, 2]]

@pytest.mark.parametrize("x", [pytest.param(n) for n in range(3)])
def test_parameter_sets(x) -> None:
    reveal_type(x)  # revealed: x@test_parameter_sets

@pytest.mark.parametrize("x, y", rows())
def test_rows(x, y) -> None:
    reveal_type(x)  # revealed: x@test_rows
```

A name is typed only where every value pytest may pass it is read. A mark a variable holds, whose
lists may be changed through it, and a mark given no values, which pytest skips, leave the parameter
as it was. So does an `indirect` that is not known, which may pass the name to the fixture instead:

`test_unread.py`:

```py
import pytest

held = pytest.mark.parametrize("x", [1])

def indirect() -> bool:
    return False

@held
def test_held(x) -> None:
    reveal_type(x)  # revealed: x@test_held

@pytest.mark.parametrize("x", [])
def test_empty(x) -> None:
    reveal_type(x)  # revealed: x@test_empty

@pytest.mark.parametrize("x", [1], indirect=indirect())
def test_unknown_indirect(x) -> None:
    reveal_type(x)  # revealed: x@test_unknown_indirect
```

A value of a mark of one name that may be a `ParameterSet` is taken apart by pytest, so it is not
the value either:

`test_parameter_set.py`:

```py
import pytest

SET = pytest.param(1)

@pytest.mark.parametrize("x", [SET])
def test_parameter_set(x) -> None:
    reveal_type(x)  # revealed: x@test_parameter_set
```

A `pytest_generate_tests` hook that may change the marks of the test before pytest applies them
leaves its names untyped, as does a mark or a `pytestmark` written to a test by the module's code:

`hooked/conftest.py`:

```py
def pytest_generate_tests(metafunc):
    metafunc.definition.add_marker("slow")
```

`hooked/test_hooked.py`:

```py
import pytest

@pytest.mark.parametrize("x", [1])
def test_hooked(x) -> None:
    reveal_type(x)  # revealed: x@test_hooked
```

`test_applied.py`:

```py
import pytest

@pytest.mark.parametrize("x", [1])
def test_applied(x) -> None:
    reveal_type(x)  # revealed: x@test_applied

pytest.mark.slow(test_applied)
```

A `.by` test module is read the same way:

`test_based.by`:

```by
import pytest

@pytest.mark.parametrize("x, y", [(1, "a"), (2, "b")])
def test_based(x, y) -> None:
    reveal_type(x)  # revealed: 1 | 2
    reveal_type(y)  # revealed: "a" | "b"
```

## An annotated parametrized parameter is checked against its values

A value of a type the parameter's annotation does not accept is reported where it is written. A
value of a gradual type is not checked, and neither are the values of a name whose values are not
all read:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import FixtureRequest as FixtureRequest
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
from typing import Any, Callable, NamedTuple, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class ParameterSet(NamedTuple):
    values: tuple[object, ...]
    marks: tuple[Any, ...]
    id: str | None

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> ParameterSet: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureRequest:
    param: Any
    def getfixturevalue(self, argname: str) -> Any: ...

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_checked.py`:

```py
from typing import Any, TypeVar
import pytest

def anything() -> Any: ...

T = TypeVar("T")

# error: [invalid-fixture-type] "`parametrize` passes `Literal["a"]` to `x`, which is annotated `int`"
@pytest.mark.parametrize("x", [1, "a"])
def test_checked(x: int) -> None: ...

# error: [invalid-fixture-type] "`parametrize` passes `Literal[b"b"]` to `y`, which is annotated `str`"
@pytest.mark.parametrize("x, y", [(1, "a"), (anything(), b"b")])
def test_row(x: int, y: str) -> None: ...
@pytest.mark.parametrize("x", [1, None])
def test_accepted(x: int | None) -> None: ...  # ok
@pytest.mark.parametrize("x", [1, "a"])
def test_generic(x: T) -> None: ...  # ok
```

Each value is checked as the value of an assignment to the annotation is, `x: list[float] = [1]`,
with the annotation as its context, so a display or a call the annotation accepts is not reported:

`test_context.py`:

```py
from typing import Generic, TypedDict, TypeVar
import pytest

T = TypeVar("T")

class Movie(TypedDict):
    name: str
    year: int

class Box(Generic[T]):
    def __init__(self, value: T) -> None: ...

@pytest.mark.parametrize("x", [[1, 2], []])
def test_list(x: list[float]) -> None: ...  # ok
@pytest.mark.parametrize("m", [{"name": "a", "year": 1}])
def test_typeddict(m: Movie) -> None: ...  # ok
@pytest.mark.parametrize("b", [Box(1)])
def test_box(b: Box[float]) -> None: ...  # ok

# error: [invalid-fixture-type] "`parametrize` passes `list[str]` to `x`, which is annotated `list[int | float]`"
@pytest.mark.parametrize("x", [[1], ["s"]])
def test_wrong_list(x: list[float]) -> None: ...

# error: [invalid-fixture-type] "`parametrize` passes `dict[str, str]` to `m`, which is annotated `Movie`"
@pytest.mark.parametrize("m", [{"name": "a"}])
def test_missing_key(m: Movie) -> None: ...

# error: [invalid-fixture-type] "`parametrize` passes `Box[str]` to `b`, which is annotated `Box[int | float]`"
@pytest.mark.parametrize("b", [Box("s")])
def test_wrong_box(b: Box[float]) -> None: ...
```

An element of an iterable pytest iterates has the type iterating it gives, whatever the annotation,
and is reported at the iterable:

`test_iterated.py`:

```py
import pytest

def mixed() -> list[int | str]:
    return [1, "a"]

def lists() -> list[list[int]]:
    return [[1]]

# error: [invalid-fixture-type] "`parametrize` passes `int | str` to `x`, which is annotated `int`"
@pytest.mark.parametrize("x", mixed())
def test_mixed(x: int) -> None: ...

# error: [invalid-fixture-type] "`parametrize` passes `list[int]` to `x`, which is annotated `list[int | float]`"
@pytest.mark.parametrize("x", lists())
def test_lists(x: list[float]) -> None: ...
```

A value holding a lambda is not read (see below), so it is not checked either, where an assignment
of it is. The parameter is reported instead as one whose value cannot be verified:

`test_unchecked_lambda.py`:

```py
from typing import Callable
import pytest

# error: [invalid-assignment]
f: Callable[[int], str] = lambda v: v

@pytest.mark.parametrize("g", [lambda v: v])
# error: [unverifiable-fixture-type] "where a `parametrize` mark passes `g` values that are not read"
def test_lambda(g: Callable[[int], str]) -> None: ...
```

A `.by` module's `float` holds no `int`, so there `[1]` is reported as its assignment is:

`test_context_based.by`:

```by
import pytest

@pytest.mark.parametrize("x", [[1.5, 2.5]])
def test_list(x: list[float]) -> None: ...  # ok

# error: [invalid-assignment]
ints: list[float] = [1]

# error: [invalid-fixture-type] "`parametrize` passes `list[int]` to `x`, which is annotated `list[float]`"
@pytest.mark.parametrize("x", [[1]])
def test_wrong_list(x: list[float]) -> None: ...
```

Each value is reported with the parameter it is passed to:

`test_snapshot.py`:

```py
import pytest

@pytest.mark.parametrize(
    "number",
    [
        1,
        # snapshot: invalid-fixture-type
        "two",
    ],
)
def test_number(number: int) -> None: ...
```

```snapshot
error[invalid-fixture-type]: `parametrize` passes `Literal["two"]` to `number`, which is annotated `int`
  --> src/test_snapshot.py:8:9
   |
 8 |         "two",
   |         ^^^^^
 9 |     ],
10 | )
11 | def test_number(number: int) -> None: ...
   |                 ------ passed to this parameter
```

The values of a mark a variable holds are not all read, as they may be changed through it, so none
is checked, and the parameter is reported as one whose value cannot be verified:

`test_unchecked.py`:

```py
import pytest

held = pytest.mark.parametrize("x", ["a"])

@held
# error: [unverifiable-fixture-type] "where a `parametrize` mark passes `x` values that are not read"
def test_held(x: int) -> None: ...
```

## `request.param` holds what pytest passes the fixture

pytest passes a fixture with `params` each of them as `request.param`, and a `parametrize` mark
passes a fixture the values of the names it passes indirectly. Where the fixture is written,
`request.param` takes the types of its `params`. An unannotated fixture that returns it provides
what an undeclared attribute assigned that value would declare, so the tests that use it see the
promoted type:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import FixtureRequest as FixtureRequest
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
from typing import Any, Callable, NamedTuple, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class ParameterSet(NamedTuple):
    values: tuple[object, ...]
    marks: tuple[Any, ...]
    id: str | None

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> ParameterSet: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureRequest:
    param: Any
    def getfixturevalue(self, argname: str) -> Any: ...

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_request.py`:

```py
import pytest

@pytest.fixture(params=[1, "a"])
def number(request):
    reveal_type(request.param)  # revealed: Literal[1, "a"]
    return request.param

def test_number(number) -> None:
    reveal_type(number)  # revealed: int | str
```

The values a test's mark passes a fixture indirectly are not read where the fixture is written, so a
fixture with no `params` leaves `request.param` as pytest declares it. An annotated local gives it a
type:

`test_indirect_only.py`:

```py
import pytest

@pytest.fixture
def user(request):
    reveal_type(request.param)  # revealed: Any
    name: str = request.param
    return {"name": name}

@pytest.mark.parametrize("user", ["ann"], indirect=True)
def test_ann(user) -> None:
    reveal_type(user)  # revealed: dict[str, str]

@pytest.mark.parametrize("user, other", [("bob", 1)], indirect=["user"])
def test_bob(user, other) -> None:
    reveal_type(user)  # revealed: dict[str, str]
    reveal_type(other)  # revealed: Literal[1]
```

A mark that passes a fixture with `params` values indirectly hands it those instead, but where the
fixture is written `request.param` takes the types of its `params`, and the fixture provides their
promoted type. A test whose mark passes a value of another type is reported where the fixture reads
`request.param` (see below):

`test_level.py`:

```py
import pytest

@pytest.fixture(params=[1])
def level(request):
    # error: [inconsistent-fixture-type] "Fixture `level` is set up for `test_level` collected under `test_level.py`, where `request.param` is passed `Literal["high"]`, but its body was typed with `Literal[1]`"
    reveal_type(request.param)  # revealed: Literal[1]
    return request.param

@pytest.mark.parametrize("level", ["high"], indirect=True)
def test_level(level) -> None:
    reveal_type(level)  # revealed: int
```

`request.param` is left as pytest declares it where a hook of the fixture's own module or of a
`conftest.py` above it may parametrize the tests:

`generated/conftest.py`:

```py
def pytest_generate_tests(metafunc):
    if "port" in metafunc.fixturenames:
        metafunc.parametrize("port", [b"80"], indirect=True)
```

`generated/test_generated.py`:

```py
import pytest

@pytest.fixture(params=[8080])
def port(request):
    reveal_type(request.param)  # revealed: Any
    return request.param

def test_port(port) -> None: ...
```

pytest gives the parametrization to the name, so a fixture that overrides another of its name and
asks for it reads the `params` of the fixture it overrides as its own `request.param`:

`overriding/conftest.py`:

```py
import pytest

@pytest.fixture(params=[1])
def base(request):
    return request.param
```

`overriding/test_overriding.py`:

```py
import pytest

@pytest.fixture
def base(base, request):
    reveal_type(request.param)  # revealed: Literal[1]
    return base

def test_base(base) -> None: ...
```

## A parametrized value is typed as a binding's value

Each value is typed as it would be as the value of a binding of its own written where the mark is,
`x = value`, rather than by what the mark's call expects of it, so the parameter takes the type of
what pytest passes it. A list, set or dict display, a comprehension and a call are typed this way
too. These examples run without `sound-types`, which types an empty display otherwise (see the next
section):

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import FixtureRequest as FixtureRequest
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
from typing import Any, Callable, NamedTuple, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class ParameterSet(NamedTuple):
    values: tuple[object, ...]
    marks: tuple[Any, ...]
    id: str | None

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> ParameterSet: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureRequest:
    param: Any
    def getfixturevalue(self, argname: str) -> Any: ...

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_displays.py`:

```py
import pytest

empty = []

@pytest.mark.parametrize("t", [[]])
def test_empty_list(t) -> None:
    reveal_type(empty)  # revealed: list[Unknown]
    reveal_type(t)  # revealed: list[Unknown]
    t.append(1)  # ok

@pytest.mark.parametrize("d", [{}])
def test_empty_dict(d) -> None:
    reveal_type(d)  # revealed: dict[Unknown, Unknown]

floats = [3.5]

@pytest.mark.parametrize("x", [[1, 2], [3.5]])
def test_list(x) -> None:
    reveal_type(floats)  # revealed: list[int | float]
    reveal_type(x)  # revealed: list[int] | list[int | float]

@pytest.mark.parametrize("s", [{1, 2}])
def test_set(s) -> None:
    reveal_type(s)  # revealed: set[int]

@pytest.mark.parametrize("m", [{"k": 1}])
def test_dict(m) -> None:
    reveal_type(m)  # revealed: dict[str, int]

@pytest.mark.parametrize("n", [{"k": [1, (2, "b")]}])
def test_nested(n) -> None:
    reveal_type(n)  # revealed: dict[str, list[int | tuple[int, str]]]

@pytest.mark.parametrize("p", [(1, "a")])
def test_tuple(p) -> None:
    reveal_type(p)  # revealed: tuple[Literal[1], Literal["a"]]
```

A call is typed by what it returns, a constructor's by the instance it makes:

`test_calls.py`:

```py
from decimal import Decimal
from enum import Enum
from pathlib import Path
import pytest

class Color(Enum):
    RED = "red"

def make() -> list[int]:
    return [1]

@pytest.mark.parametrize("c", [make()])
def test_called(c) -> None:
    reveal_type(c)  # revealed: list[int]

@pytest.mark.parametrize("v", [Decimal("1"), Path("a")])
def test_constructed(v) -> None:
    reveal_type(v)  # revealed: Decimal | Path

@pytest.mark.parametrize("e", [Color("red")])
def test_enum(e) -> None:
    reveal_type(e)  # revealed: Color

@pytest.mark.parametrize("x", [pytest.param([1], id="one")])
def test_param(x) -> None:
    reveal_type(x)  # revealed: list[int]
```

An overloaded function is typed by the overload its arguments choose:

`test_overload.py`:

```py
from typing import overload
import pytest

@overload
def convert(x: int) -> int: ...
@overload
def convert(x: str) -> str: ...
def convert(x: int | str) -> int | str:
    return x

@pytest.mark.parametrize("c", [convert("a")])
def test_overload(c) -> None:
    reveal_type(c)  # revealed: str
```

A comprehension is typed as a binding of it is:

`test_built.py`:

```py
import pytest

@pytest.mark.parametrize("x", [[n for n in range(3)], {n: str(n) for n in range(3)}])
def test_comprehension(x) -> None:
    reveal_type(x)  # revealed: list[int] | dict[int, str]
```

A name an assignment expression binds in a row holds its value for the rest of the row:

`test_walrus.py`:

```py
import pytest

@pytest.mark.parametrize("x, y", [((w := [1]), w)])
def test_walrus(x, y) -> None:
    reveal_type(x)  # revealed: list[int]
    reveal_type(y)  # revealed: list[int]
```

A mark of a class body is read the same way:

`test_class_body.py`:

```py
import pytest

class TestBody:
    pytestmark = [pytest.mark.parametrize("c", [{"k": b"v"}])]

    @pytest.mark.parametrize("m", [[True]])
    def test_method(self, c, m) -> None:
        reveal_type(c)  # revealed: dict[str, bytes]
        reveal_type(m)  # revealed: list[bool]
```

A value holding a lambda, anywhere in it, is not read. The checker types a lambda's body once, with
the parameter types the statement that holds it gives it, so the body of a lambda written in a mark
is typed by the mark's call rather than as it would be in `x = lambda v: v`. A lambda a binding of
its own holds is typed by that binding:

`test_lambda.py`:

```py
import pytest

f = lambda v: v + 1

@pytest.mark.parametrize("g", [lambda v: v + 1])
def test_lambda(g) -> None:
    reveal_type(g)  # revealed: g@test_lambda

@pytest.mark.parametrize("g", [lambda v=1: v])
def test_default(g) -> None:
    reveal_type(g)  # revealed: g@test_default

@pytest.mark.parametrize("g", [[lambda: 1], list(map(lambda v: v, [1])), (1, lambda: 2)])
def test_nested(g) -> None:
    reveal_type(g)  # revealed: g@test_nested

@pytest.mark.parametrize("g", [f])
def test_bound(g) -> None:
    reveal_type(g)  # revealed: (v) -> Unknown
```

A row mixes values of every kind, each name taking the values at its position:

`test_rows.py`:

```py
import pytest

@pytest.mark.parametrize(
    "a, b",
    [
        (2, 4),
        ("x", None),
        (1.5, [1]),
    ],
)
def test_ids(a, b) -> None:
    reveal_type(a)  # revealed: Literal[2, "x"] | float
    reveal_type(b)  # revealed: Literal[4] | None | list[int]

@pytest.mark.parametrize("b", [4, None, [1]])
def test_one(b) -> None:
    reveal_type(b)  # revealed: Literal[4] | None | list[int]
```

A `.by` test module is read the same way:

`test_displays_based.by`:

```by
import pytest

@pytest.mark.parametrize("x, y", [([1], {"k": 2.5}), ([], {})])
def test_based(x, y) -> None:
    reveal_type(x)  # revealed: list[int] | list[Unknown]
    reveal_type(y)  # revealed: dict[str, float] | dict[Unknown, Unknown]
```

The fixture a name is passed to indirectly still gives the test its value, and its `params` are
typed the same way as its `request.param`:

`test_indirect.py`:

```py
import pytest

@pytest.fixture(params=[{"k": 1}])
def config(request):
    reveal_type(request.param)  # revealed: dict[str, int]
    return len(request.param)

@pytest.mark.parametrize("config", [{"k": 2}], indirect=True)
def test_config(config) -> None:
    reveal_type(config)  # revealed: int
```

A parameter pytest passes no argument, one with a default, which pytest refuses to parametrize, or
one that can only be passed by position, takes nothing from a mark, and neither does `request`,
which pytest refuses to parametrize:

`test_unpassed.py`:

```py
import pytest

# error: [invalid-parametrize]
@pytest.mark.parametrize("default", [1])
def test_default(default=5) -> None:
    reveal_type(default)  # revealed: default@test_default

# error: [invalid-parametrize]
@pytest.mark.parametrize("only", [1])
def test_positional_only(only, /) -> None:
    reveal_type(only)  # revealed: only@test_positional_only

# error: [invalid-parametrize]
@pytest.mark.parametrize("request", [1])
def test_request(request) -> None:
    reveal_type(request)  # revealed: request@test_request
```

## An empty display holds nothing under `sound-types`

Under `sound-types`, which the default `strict` preset turns on, a display or a constructor call
that holds nothing leaves its element type unsolved as `Never`, as it does outside a binding whose
later uses widen it, and as a fixture returning `[]` is typed. A parameter it is passed to is typed
the same way:

```toml
[environment]
python = "/.venv"

[analysis]
sound-types = true
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import FixtureRequest as FixtureRequest
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
from typing import Any, Callable, NamedTuple, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class ParameterSet(NamedTuple):
    values: tuple[object, ...]
    marks: tuple[Any, ...]
    id: str | None

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> ParameterSet: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureRequest:
    param: Any
    def getfixturevalue(self, argname: str) -> Any: ...

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_empty.py`:

```py
import pytest

@pytest.fixture
def made():
    return []

@pytest.mark.parametrize("t", [[], set()])
def test_empty(t, made) -> None:
    reveal_type(made)  # revealed: list[Never]
    reveal_type(t)  # revealed: list[Never] | set[Never]

@pytest.mark.parametrize("t", [[], [1]])
def test_empty_and_not(t) -> None:
    reveal_type(t)  # revealed: list[Never] | list[int]
    # error: [invalid-argument-type]
    t.append(1)
```

## What may change what a test is passed

The values a mark passes are what pytest passes the test only where nothing else may change them. A
hook that reaches the marks of a test may change the lists their values are written in:
`metafunc.function`, `metafunc.module` and `metafunc.cls` hold the test's function, module and
class, and a collector or an item holds them too. A name pytest passes the tests of a module such a
hook serves is left untyped:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import FixtureRequest as FixtureRequest
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
from typing import Any, Callable, NamedTuple, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class ParameterSet(NamedTuple):
    values: tuple[object, ...]
    marks: tuple[Any, ...]
    id: str | None

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> ParameterSet: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureRequest:
    param: Any
    def getfixturevalue(self, argname: str) -> Any: ...

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`function/conftest.py`:

```py
def pytest_generate_tests(metafunc):
    metafunc.function.pytestmark[0].args[1].append("s")
```

`function/test_function.py`:

```py
import pytest

@pytest.mark.parametrize("x", [1])
def test_function(x) -> None:
    reveal_type(x)  # revealed: x@test_function
```

`module/conftest.py`:

```py
def pytest_generate_tests(metafunc):
    metafunc.module.pytestmark[0].args[1].append("s")
```

`module/test_module.py`:

```py
import pytest

pytestmark = [pytest.mark.parametrize("m", [1])]

def test_module(m) -> None:
    reveal_type(m)  # revealed: m@test_module
```

`item/conftest.py`:

```py
def pytest_pycollect_makeitem(collector, name, obj):
    for mark in getattr(obj, "pytestmark", []):
        mark.args[1].append("s")
```

`item/test_item.py`:

```py
import pytest

@pytest.mark.parametrize("x", [1])
def test_item(x) -> None:
    reveal_type(x)  # revealed: x@test_item
```

A collection hook, which pytest calls with the collectors and items of the whole session, is not
read where a test is written, so a `pytest_make_collect_report` or a `pytest_collection_modifyitems`
that changes what a test is passed leaves the values typed:

`report/conftest.py`:

```py
def pytest_make_collect_report(collector):
    for mark in collector.obj.pytestmark:
        mark.args[1].append("s")
```

`report/test_report.py`:

```py
import pytest

pytestmark = [pytest.mark.parametrize("m", [1])]

def test_report(m) -> None:
    reveal_type(m)  # revealed: Literal[1]
```

`callspec/conftest.py`:

```py
def pytest_collection_modifyitems(items):
    for item in items:
        item.callspec.params["s"] = "modified"
```

`callspec/test_callspec.py`:

```py
import pytest

@pytest.mark.parametrize("s", [1])
def test_callspec(s) -> None:
    reveal_type(s)  # revealed: Literal[1]
```

and a value the parameter's annotation does not admit is reported where it is written, as it is
anywhere else:

`callspec/test_callspec_annotated.py`:

```py
import pytest

# error: [invalid-fixture-type] "`parametrize` passes `Literal[b"x"]` to `t`, which is annotated `str`"
@pytest.mark.parametrize("t", [b"x"])
def test_annotated(t: str) -> None: ...
```

pytest passes a directly parametrized name through a fixture of its own, and gives the test the
value its `pytest_fixture_setup` caches on that fixture's definition rather than what the hook
returns. Another implementation of the hook changes the value only by writing that cache, which is
pytest's own state and is not read, so the value stays typed:

`setup/conftest.py`:

```py
def pytest_fixture_setup(fixturedef, request):
    fixturedef.cached_result = ("hooked", fixturedef.cache_key(request), None)
    return "hooked"
```

`setup/test_setup.py`:

```py
import pytest

@pytest.mark.parametrize("s", [1])
def test_setup(s) -> None:
    reveal_type(s)  # revealed: Literal[1]
```

A hook that reads a `pytestmark`, of any object, may change the marks it holds, however it reached
the object:

`namespace/conftest.py`:

```py
import sys

def pytest_generate_tests(metafunc):
    module = sys.modules[metafunc.function.__module__]
    for mark in module.pytestmark:
        mark.args[1].append("s")
```

`namespace/test_namespace.py`:

```py
import pytest

pytestmark = [pytest.mark.parametrize("m", [1])]

def test_namespace(m) -> None:
    reveal_type(m)  # revealed: m@test_namespace
```

## A hook that only reads what the test's function, class or module hold

A `pytest_generate_tests` hook that only reads what the test's function, class or module hold, other
than their `pytestmark`, changes no mark. pytest's own example of a per-class configuration is one,
and the errors pytest raises applying the marks are still reported:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import FixtureRequest as FixtureRequest
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
from typing import Any, Callable, NamedTuple, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class ParameterSet(NamedTuple):
    values: tuple[object, ...]
    marks: tuple[Any, ...]
    id: str | None

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> ParameterSet: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureRequest:
    param: Any
    def getfixturevalue(self, argname: str) -> Any: ...

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`reading/conftest.py`:

```py
def pytest_generate_tests(metafunc):
    if metafunc.cls is None and metafunc.function.__name__ == "test_reading":
        return
    if getattr(metafunc.module, "EXTRA", None):
        funcarglist = metafunc.cls.params.get(metafunc.function.__name__, [])
        metafunc.parametrize("y", funcarglist)
```

`reading/test_reading.py`:

```py
import pytest

@pytest.mark.parametrize("x", [1])
def test_reading(x) -> None:
    reveal_type(x)  # revealed: Literal[1]

# error: [invalid-parametrize] "parametrize value set has 1 value, but 2 names were given"
@pytest.mark.parametrize("x, z", [(1,)])
def test_arity(x, z) -> None: ...
```

## The modules a run may collect a test from

Which modules pytest collects depends on how it is run: a module outside `testpaths`, or one
`python_files` does not name, is collected when a run names it. A test's body is typed with the
values its home passes, and a fixture's `request.param` with its own `params`, whichever modules
collect the test or use the fixture with marks of their own:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import FixtureRequest as FixtureRequest
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
from typing import Any, Callable, NamedTuple, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class ParameterSet(NamedTuple):
    values: tuple[object, ...]
    marks: tuple[Any, ...]
    id: str | None

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> ParameterSet: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureRequest:
    param: Any
    def getfixturevalue(self, argname: str) -> Any: ...

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
testpaths = ["tests"]
python_files = ["test_*.py"]
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def shared(request):
    reveal_type(request.param)  # revealed: Any
    return request.param
```

`tests/__init__.py`:

```py
```

`tests/test_one.py`:

```py
import pytest

pytestmark = pytest.mark.parametrize("m", [1])

class TestOne:
    def test_method(self, m) -> None:
        reveal_type(m)  # revealed: Literal[1]
```

`tests/test_shared.py`:

```py
import pytest

@pytest.mark.parametrize("shared", [1], indirect=True)
def test_one(shared) -> None: ...
```

`test_root.py`:

```py
import pytest

@pytest.mark.parametrize("shared", ["root", None], indirect=True)
def test_root(shared) -> None: ...
```

`checks.py`:

```py
import pytest

@pytest.mark.parametrize("shared", ["named"], indirect=True)
def test_named(shared) -> None: ...
```

`other/__init__.py`:

```py
```

`other/test_b.py`:

```py
import pytest
from tests.test_one import TestOne

pytestmark = pytest.mark.parametrize("m", ["b"])
```

A module that imports a fixture under another name registers it under that name too, and may pass it
values by that name, which do not change the type either:

`test_alias_a.py`:

```py
import pytest

@pytest.fixture(params=[1, 2])
def fx(request):
    reveal_type(request.param)  # revealed: Literal[1, 2]
    return request.param

fz = fx
```

`test_alias_b.py`:

```py
import pytest
from test_alias_a import fx as fy

@pytest.mark.parametrize("fy", ["t"], indirect=True)
def test_fy(fy) -> None: ...
```

`test_alias_c.py`:

```py
import pytest
from test_alias_a import fz

@pytest.mark.parametrize("fz", ["u"], indirect=True)
def test_fz(fz) -> None: ...
```

## `request.param` of a fixture a star import holds

A module that holds a fixture through a star import is read by what the import binds, which infers
the fixture, whose type is recovered from a body that reads `request.param`. The two are settled
together, starting from a `request.param` that is not read, and the fixture provides the promoted
type of its `params`:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import FixtureRequest as FixtureRequest
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
from typing import Any, Callable, NamedTuple, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class ParameterSet(NamedTuple):
    values: tuple[object, ...]
    marks: tuple[Any, ...]
    id: str | None

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> ParameterSet: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureRequest:
    param: Any
    def getfixturevalue(self, argname: str) -> Any: ...

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`tests/__init__.py`:

```py
```

`tests/conftest.py`:

```py
import pytest

@pytest.fixture(params=["sqlite", "postgres"])
def backend(request):
    return request.param
```

`tests/test_db.py`:

```py
from tests.conftest import *

def test_backend(backend) -> None:
    reveal_type(backend)  # revealed: str
```

A value of a mark may call the test itself, whose type is recovered from its body. Whether a
`parametrize` mark passes `fx` a parameter is still read, as a `request.param` pytest never passes
is reported, though the values are not where `fx` is written:

`tests/test_cycle.py`:

```py
import pytest

def helper():
    return test_a(1)

@pytest.mark.parametrize("x", [helper()])
def test_a(x):
    return x

@pytest.fixture
def fx(request):
    return request.param

@pytest.mark.parametrize("fx", [1], indirect=True)
def test_b(fx) -> None:
    reveal_type(fx)  # revealed: fx@test_b
```

## `request.param` of a fixture another of its name overrides

A fixture that overrides another of its name hands it its own parameter when it asks for it, by a
parameter or through `request.getfixturevalue`, which may look any name up. The fixture it overrides
does not see the override where it is written, so its `request.param` is left as pytest declares it,
as is that of a fixture with no `params` that marks pass a parameter indirectly:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import FixtureRequest as FixtureRequest
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
from typing import Any, Callable, NamedTuple, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class ParameterSet(NamedTuple):
    values: tuple[object, ...]
    marks: tuple[Any, ...]
    id: str | None

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> ParameterSet: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureRequest:
    param: Any
    def getfixturevalue(self, argname: str) -> Any: ...

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def shared(request):
    reveal_type(request.param)  # revealed: Any
    return request.param

@pytest.fixture
def other(request):
    reveal_type(request.param)  # revealed: Any
    return request.param
```

`test_overriding.py`:

```py
import pytest

@pytest.fixture(params=["s"])
def shared(request):
    return request.getfixturevalue("shared")

def test_overriding(shared) -> None: ...
```

`test_other.py`:

```py
import pytest

@pytest.fixture
def other() -> str:
    return "own"

@pytest.mark.parametrize("other", [1], indirect=True)
def test_conftest(other) -> None: ...
```

`sub/test_sub.py`:

```py
import pytest

@pytest.mark.parametrize("other", [1], indirect=True)
def test_sub(other) -> None: ...
```

## `request.param` is checked at each test that sets the fixture up

Where a fixture is written, `request.param` takes the types of the `params` along its chain there,
but pytest passes it what each test it is set up for parametrizes its name with. Every fixture of
the name pytest sets up for the test is passed the same parameter, so a test that passes one of
another type is reported where the fixture first reads `request.param`, naming where pytest collects
the test:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import FixtureRequest as FixtureRequest
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
from typing import Any, Callable, NamedTuple, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class ParameterSet(NamedTuple):
    values: tuple[object, ...]
    marks: tuple[Any, ...]
    id: str | None

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> ParameterSet: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureRequest:
    param: Any
    def getfixturevalue(self, argname: str) -> Any: ...

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

A `parametrize` mark of the test that passes the name indirectly passes its values:

`marked/conftest.py`:

```py
import pytest

@pytest.fixture(params=["eu", "us"])
def region(request):
    # error: [inconsistent-fixture-type] "Fixture `region` is set up for `test_high` collected under `marked/test_marked.py`, where `request.param` is passed `Literal["high"]`, but its body was typed with `Literal["eu", "us"]`"
    reveal_type(request.param)  # revealed: Literal["eu", "us"]
    return request.param
```

`marked/test_marked.py`:

```py
import pytest

@pytest.mark.parametrize("region", ["eu"], indirect=True)
def test_eu(region) -> None: ...
@pytest.mark.parametrize("region", ["high"], indirect=True)
def test_high(region) -> None: ...
```

Otherwise pytest takes the `params` of the nearest fixture of the name that declares any, stepping
to the fixture each one overrides while it asks for it. An override nearer the test that declares
`params` of its own and asks for the fixture it overrides passes those to both:

`override/conftest.py`:

```py
import pytest

@pytest.fixture(params=[1])
def level(request):
    # error: [inconsistent-fixture-type] "Fixture `level` is set up for `test_override` collected under `override/sub/test_override.py`, where `request.param` is passed `Literal["high", "low"]`, but its body was typed with `Literal[1]`"
    return request.param
```

`override/sub/test_override.py`:

```py
import pytest

@pytest.fixture(params=["high", "low"])
def level(level, request):
    return (level, request.param)

def test_override(level) -> None: ...
```

Where what a test passes cannot be read, such as `params` that are not written out as a list or
tuple, the read is reported as unverifiable, naming that source:

`unread/conftest.py`:

```py
import pytest

@pytest.fixture(params=[b"a"])
def code(request):
    # error: [unverifiable-fixture-type] "Fixture `code` is set up for `test_unread` collected under `unread/sub/test_unread.py`, where the parametrization of fixture `code` of `unread/sub/test_unread.py` is not read, so `request.param` cannot be verified against `Literal[b"a"]`, the type its body was typed with"
    return request.param
```

`unread/sub/test_unread.py`:

```py
import pytest

CODES = [b"b"]

@pytest.fixture(params=CODES)
def code(code):
    return code

def test_unread(code) -> None: ...
```

## `getfixturevalue` is checked at each test that runs it

Where a test or a fixture is written, `request.getfixturevalue("name")` takes the type of what that
place gives the name, but pytest gives it what each test it runs for gives the name there. A test
collected under another module, or a fixture set up for a test that overrides the fixture it asks
for, is reported where the call is made, naming where pytest collects the test:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import FixtureRequest as FixtureRequest
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
from typing import Any, Callable, NamedTuple, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class ParameterSet(NamedTuple):
    values: tuple[object, ...]
    marks: tuple[Any, ...]
    id: str | None

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> ParameterSet: ...
```

`/.venv/<path-to-site-packages>/_pytest/fixtures.pyi`:

```pyi
from typing import Any, Callable, overload

class FixtureRequest:
    param: Any
    def getfixturevalue(self, argname: str) -> Any: ...

class FixtureFunctionDefinition: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`imported/conftest.py`:

```py
import pytest

@pytest.fixture
def db() -> str:
    return "db"

@pytest.fixture
def client(request):
    # error: [inconsistent-fixture-type] "Fixture `client` is set up for `test_client` collected under `imported/sub/test_sub.py`, where `getfixturevalue("db")` gives `int`, but its body was typed with `str`"
    value = request.getfixturevalue("db")
    reveal_type(value)  # revealed: str
    return value
```

`imported/test_home.py`:

```py
def test_db(request) -> None:
    # error: [inconsistent-fixture-type] "`test_db` is collected under `imported/sub/test_sub.py`, where `getfixturevalue("db")` gives `int`, but its body was typed with `str`"
    reveal_type(request.getfixturevalue("db"))  # revealed: str

def test_client(client) -> None: ...
```

`imported/sub/test_sub.py`:

```py
import pytest

from imported.test_home import test_client, test_db

@pytest.fixture
def db() -> int:
    return 1
```

A `pytest_pyfunc_call` hook that calls the test in pytest's place may pass it any `request`, so what
the test's calls give is reported as unverifiable there:

`calls/conftest.py`:

```py
import pytest

@pytest.fixture
def db() -> str:
    return "db"

def pytest_pyfunc_call(pyfuncitem):
    pyfuncitem.obj()
    return True
```

`calls/test_calls.py`:

```py
# error: [unverifiable-fixture-type] "may pass `request` any value, so `request` cannot be verified against `FixtureRequest`"
def test_db(request) -> None:
    # error: [unverifiable-fixture-type] "`test_db` is collected under `calls/test_calls.py`, where a `pytest_pyfunc_call` hook of `calls/conftest.py` calls the test in pytest's place, and may pass `request` any value, so `getfixturevalue("db")` cannot be verified against `str`, the type its body was typed with"
    request.getfixturevalue("db")
```

## `request.param` of a fixture pytest passes no parameter

pytest sets `request.param` only for a fixture it passes a parameter, through its `params` or a
`parametrize` mark that passes it indirectly. A fixture with neither fails every test that uses it
with an `AttributeError` where it reads `request.param`, and so does a test, which pytest never
passes a parameter:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import FixtureRequest as FixtureRequest
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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

class FixtureRequest:
    param: Any
    def getfixturevalue(self, argname: str) -> Any: ...

class FixtureFunctionDefinition:
    def __call__(self, *args: Any, **kwargs: Any) -> Any: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: Any = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: Any = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_missing.py`:

```py
import pytest

@pytest.fixture
def number(request) -> int:
    # snapshot: missing-request-param
    return request.param

def test_number(number) -> None: ...
def test_reads(request) -> None:
    request.param  # error: [missing-request-param] "`request.param` is read, but pytest passes test `test_reads` no parameter"
```

```snapshot
error[missing-request-param]: `request.param` is read, but pytest passes fixture `number` no parameter
 --> src/test_missing.py:6:12
  |
6 |     return request.param
  |            ^^^^^^^^^^^^^
info: it declares no `params`, and no `parametrize` mark passes it one with `indirect`
info: pytest fails every test that uses it with `AttributeError: 'SubRequest' object has no attribute 'param'`
```

A fixture with `params`, even empty ones, which have pytest skip the test, or one that any mark
passes a parameter indirectly, is not reported. A mark passes the parameter only to the tests it
marks, but a fixture is checked as a whole:

`test_passed.py`:

```py
import pytest

@pytest.fixture(params=[1])
def declared(request) -> int:
    return request.param  # ok

@pytest.fixture(params=[])
def empty(request) -> int:
    return request.param  # ok

@pytest.fixture
def indirect(request) -> int:
    return request.param  # ok

def test_declared(declared, empty) -> None: ...
@pytest.mark.parametrize("indirect", [1], indirect=True)
def test_indirect(indirect) -> None: ...
def test_unparametrized(indirect) -> None: ...
```

A read is reported only where it certainly runs: one a condition or a `try` guards is not, nor one
under a `with`, whose context manager may swallow the error:

`test_guarded.py`:

```py
import pytest

@pytest.fixture
def guarded(request) -> int:
    if hasattr(request, "param"):
        return request.param  # ok
    return 0

@pytest.fixture
def caught(request) -> int:
    try:
        return request.param  # ok
    except AttributeError:
        return 0

def test_guarded(guarded, caught) -> None: ...
```

Nor is a read in a test pytest may skip, or in a fixture only such tests use, as the test is skipped
before the read runs:

`test_skipped.py`:

```py
import pytest

@pytest.fixture
def needs_param(request) -> int:
    return request.param  # ok

@pytest.mark.skip(reason="later")
def test_skip(needs_param) -> None: ...
@pytest.mark.skipif(True, reason="later")
def test_skipif(request) -> None:
    request.param  # ok
```

A fixture of a `conftest.py` is checked against the tests of every module below it, so a mark in a
test module may pass it its parameter:

`layers/conftest.py`:

```py
import pytest

@pytest.fixture
def mode(request) -> str:
    return request.param  # ok

@pytest.fixture
def level(request) -> int:
    return request.param  # error: [missing-request-param]
```

`layers/test_layers.py`:

```py
import pytest

@pytest.mark.parametrize("mode", ["fast"], indirect=True)
def test_mode(mode, level) -> None: ...
```

`request.param += 1` reads the attribute before it writes it, and `request?.param` reads it off the
`request` that is present:

`test_reads.py`:

```py
def test_increments(request) -> None:
    request.param += 1  # error: [missing-request-param]
```

`test_chained.by`:

```by
import pytest

def test_chained(request: pytest.FixtureRequest | None) -> None:
    request?.param  # error: [missing-request-param]
```

## A fixture is requested, not called

What `@pytest.fixture` gives back fails the test whenever it is called, with an exception
`except Exception` does not catch. A call of a name every binding of which that may reach it holds a
fixture is reported where the call certainly runs, in a test or a fixture, whether the decorator is
applied as one or by calling it:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import FixtureRequest as FixtureRequest
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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

class FixtureRequest:
    param: Any
    def getfixturevalue(self, argname: str) -> Any: ...

class FixtureFunctionDefinition:
    def __call__(self, *args: Any, **kwargs: Any) -> Any: ...

class FixtureFunctionMarker:
    def __call__(self, function: Callable[..., Any]) -> FixtureFunctionDefinition: ...

@overload
def fixture(
    function: Callable[..., Any], *, scope: Any = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: Any = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_called.py`:

```py
import pytest

@pytest.fixture
def user() -> str:
    return "alice"

def _make() -> str:
    return "made"

made = pytest.fixture()(_make)

def test_user() -> None:
    # snapshot: direct-fixture-call
    value = user()

def test_made() -> None:
    made()  # error: [direct-fixture-call] "Fixture `made` is called directly"

@pytest.fixture
def uses_user() -> str:
    return user()  # error: [direct-fixture-call]

def test_uses_user(uses_user) -> None: ...
```

```snapshot
error[direct-fixture-call]: Fixture `user` is called directly
  --> src/test_called.py:14:13
   |
14 |     value = user()
   |             ^^^^^^
   |
  ::: src/test_called.py:4:5
   |
 4 | def user() -> str:
   |     ---- `user` is declared a fixture here
info: pytest fails the test whenever a fixture is called; a test or fixture gets its value by requesting it as a parameter
```

A fixture `name=` gives another name is named by the name pytest finds it under:

`test_renamed.py`:

```py
import pytest

@pytest.fixture(name="account")
def make_account() -> str:
    return "alice"

def test_account() -> None:
    make_account()  # error: [direct-fixture-call] "Fixture `account` is called directly, through `make_account`"
```

A call that may not run, or whose failure pytest may not report, is not reported: one a `try` or a
`with` guards, whose handlers or context manager may catch what the call raises, one a condition
guards, one in a function that is neither a test nor a fixture, or in a `lambda`, which nothing may
call, and one in a test pytest may skip or expect to fail:

`test_may_not_fail.py`:

```py
import contextlib
import pytest

@pytest.fixture
def user() -> str:
    return "alice"

def test_caught() -> None:
    try:
        user()  # ok
    except BaseException:
        pass

def test_suppressed() -> None:
    with contextlib.suppress(BaseException):
        user()  # ok

def test_unreached() -> None:
    if False:
        user()  # ok

def helper() -> str:
    return user()  # ok

def test_lambda() -> None:
    call = lambda: user()  # ok

@pytest.mark.skip
def test_marked_skip() -> None:
    user()  # ok

@pytest.mark.skipif(True, reason="")
def test_marked_skipif() -> None:
    user()  # ok

@pytest.mark.xfail(strict=True)
def test_xfail() -> None:
    user()  # ok

if __name__ == "__main__":
    user()  # ok
```

A name that may hold something else where it is called is not reported, and neither is a fixture
that is named without being called:

`test_not_called.py`:

```py
import pytest

def flag() -> bool:
    return True

def plain() -> str:
    return "plain"

if flag():
    @pytest.fixture
    def maybe() -> str:
        return "fixture"

else:
    maybe = plain

def test_maybe() -> None:
    maybe()  # ok

@pytest.fixture
def user() -> str:
    return "alice"

def test_named() -> None:
    assert user  # ok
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
import json

automatic = json.loads("{}")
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

### pytest-asyncio's `pytest_pycollect_makeitem` hook makes no item of its own

pytest-asyncio's hook is a wrapper around the others, which replaces each item they make for a
coroutine or an asynchronous generator test with one of its own that keeps the item's fixtures. So
it gives a test no name, and a name nothing gives a test is still reported:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from pluggy import HookimplMarker
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import MarkGenerator as MarkGenerator

hookimpl: HookimplMarker
mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/pluggy/__init__.pyi`:

```pyi
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., object])

class HookimplMarker:
    @overload
    def __call__(self, function: F, *, hookwrapper: bool = False, specname: str | None = None) -> F: ...
    @overload
    def __call__(self, function: None = None, *, hookwrapper: bool = False, specname: str | None = None) -> Callable[[F], F]: ...

class PluginManager:
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
import argparse
from pluggy import PluginManager

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager(PluginManager): ...

class Config:
    option: argparse.Namespace
    pluginmanager: PytestPluginManager
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.pyi`:

```pyi
from _pytest.config import Config

def pytest_configure(config: Config) -> None: ...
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
from typing import Any, Callable

def fixture(function: Callable[..., Any]) -> Any: ...
```

`/.venv/<path-to-site-packages>/pytest_asyncio/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/pytest_asyncio/plugin.py`:

```py
import pytest

@pytest.hookimpl(specname="pytest_pycollect_makeitem", hookwrapper=True)
def pytest_pycollect_makeitem_convert_async_functions_to_subclass(collector, name, obj):
    result = yield
    result.force_result(object())
```

`/.venv/<path-to-site-packages>/pytest_asyncio-1.5.0.dist-info/entry_points.txt`:

```text
[pytest11]
asyncio = pytest_asyncio.plugin
```

`test_asyncio.py`:

```py
import pytest

@pytest.mark.parametrize("nothere", [1])  # error: [invalid-parametrize] "uses no argument `nothere`"
def test_function() -> None: ...
@pytest.mark.asyncio
@pytest.mark.parametrize("nothere", [1])  # error: [invalid-parametrize] "uses no argument `nothere`"
async def test_coroutine() -> None: ...
```

## What pytest refuses of a `parametrize` mark

pytest applies each `parametrize` mark of a test it collects, and fails the collection of the
module, or of the class the test is collected under, when it refuses one. Beyond the names the test
uses, what it refuses is read off the mark's arguments, where each value is written out, so that
nothing that runs before pytest may change it.

### Value sets

Each value set has as many values as the mark has names: a `pytest.param` its arguments, a list or
tuple its elements, and a string its characters. A value that is no sequence has no values at all:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import HIDDEN_PARAM as HIDDEN_PARAM
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
import enum
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class _HiddenParam(enum.Enum):
    token = 0

HIDDEN_PARAM = _HiddenParam.token

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> Any: ...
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
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_sets.py`:

```py
import pytest

# error: [invalid-parametrize] "parametrize value set has 1 value, but 2 names were given"
@pytest.mark.parametrize("a, b", [pytest.param(1)])
def test_param(a, b) -> None: ...

# error: [invalid-parametrize] "parametrize value set is not a sequence, but 2 names were given"
@pytest.mark.parametrize("a, b", [1])
def test_number(a, b) -> None: ...

# error: [invalid-parametrize] "parametrize value set has 3 values, but 2 names were given"
@pytest.mark.parametrize("a, b", ["xyz"])
def test_string(a, b) -> None: ...

# ok
@pytest.mark.parametrize("a, b", ["xy", pytest.param(1, 2), (3, 4)])
def test_two(a, b) -> None: ...
```

One name with a comma after it takes each value set as a sequence holding the value, from pytest
9.1:

`test_comma.py`:

```py
import pytest

# error: [invalid-parametrize] "parametrize value set is not a sequence, but 1 name was given"
@pytest.mark.parametrize("x,", [1])
def test_number(x) -> None: ...

# ok
@pytest.mark.parametrize("x,", [(1,)])
def test_tuple(x) -> None: ...
```

A value set code builds is not read:

`test_built.py`:

```py
import pytest

def rows() -> list[tuple[int, int]]:
    return [(1, 2)]

ROW = (1,)

# ok
@pytest.mark.parametrize("a, b", rows())
def test_rows(a, b) -> None: ...

# ok
@pytest.mark.parametrize("a, b", [ROW + (2,)])
def test_concatenated(a, b) -> None: ...
```

pytest runs none of the cases of a test whose mark it refuses, so it passes the test nothing to
check against its annotations:

`test_refused.py`:

```py
import pytest

# error: [invalid-parametrize] "parametrize value set has 1 value, but 2 names were given"
@pytest.mark.parametrize("a, b", [(1, 2), (3,)])
def test_typed(a: int, b: int) -> None: ...
```

The refusal fails the collector of the test, so pytest collects none of the other tests of the
module either, the tests of its classes among them:

`test_refused_module.py`:

```py
import pytest

@pytest.fixture
def number() -> int:
    return 1

def passthrough(function):
    return function

@passthrough
def test_before(number: int) -> None: ...  # ok

# error: [invalid-parametrize] "parametrize value set has 1 value, but 2 names were given"
@pytest.mark.parametrize("a, b", [(1, 2), (3,)])
def test_typed(a: int, b: int) -> None: ...

class TestGroup:
    @passthrough
    def test_in_class(self, number: int) -> None: ...  # ok
```

The collector of a test of a class is the class, so the tests of the module around it are still
collected:

`test_refused_class.py`:

```py
import pytest

@pytest.fixture
def number() -> int:
    return 1

def passthrough(function):
    return function

class TestGroup:
    # error: [invalid-parametrize] "parametrize value set has 1 value, but 2 names were given"
    @pytest.mark.parametrize("a, b", [(1, 2), (3,)])
    def test_typed(self, a: int, b: int) -> None: ...
    @passthrough
    def test_in_class(self, number: int) -> None: ...  # ok

@passthrough
# error: [unverifiable-fixture-type] "where a decorator of `test_after` that is not read may apply a mark passing `number`"
def test_after(number: int) -> None: ...
```

### Names

`request` names pytest's own fixture, and a name is passed once, by one mark or by all of them
together. pytest applies the mark nearest the `def` first, so the one above it is the one that
passes a name again:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import HIDDEN_PARAM as HIDDEN_PARAM
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
import enum
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class _HiddenParam(enum.Enum):
    token = 0

HIDDEN_PARAM = _HiddenParam.token

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> Any: ...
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
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_names.py`:

```py
import pytest

# error: [invalid-parametrize] "`request` is pytest's own fixture, which cannot be parametrized"
@pytest.mark.parametrize("request", [1])
def test_request(request) -> None: ...

# error: [invalid-parametrize] "`x` is given more than once"
@pytest.mark.parametrize("x, x", [(1, 2)])
def test_twice(x) -> None: ...

# error: [invalid-parametrize] "`x` is parametrized by another `parametrize` mark of `test_stacked` too"
@pytest.mark.parametrize("x", [1])
@pytest.mark.parametrize("x", [2])
def test_stacked(x) -> None: ...
```

pytest applies a class's marks after its test's own, so a class's mark is the one that passes a name
again. A mark of a class is checked against each test collected under it:

`test_class.py`:

```py
import pytest

# error: [invalid-parametrize] "`x` is parametrized by another `parametrize` mark of `test_again` too"
@pytest.mark.parametrize("x", [1])
class TestAgain:
    @pytest.mark.parametrize("x", [2])
    def test_again(self, x) -> None: ...

# error: [invalid-parametrize] "`test_ignores` uses no argument `y` to parametrize"
@pytest.mark.parametrize("y", [1])
class TestUnused:
    def test_uses(self, y) -> None: ...
    def test_ignores(self) -> None: ...

# ok
@pytest.mark.parametrize("z", [1])
class TestUses:
    @pytest.mark.parametrize("w", [2])
    def test_both(self, z, w) -> None: ...
```

A name a `pytest_generate_tests` hook adds is one the test uses:

`test_hook.py`:

```py
import pytest

def pytest_generate_tests(metafunc):
    metafunc.fixturenames.append("added")

# ok
@pytest.mark.parametrize("added", [1])
class TestAdded:
    def test_added(self) -> None: ...
```

### `ids`

`ids` gives as many ids as there are value sets, or none at all, and an empty `argvalues` is one
value set of its own. `pytest.HIDDEN_PARAM` leaves out the id of one value set at most:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import HIDDEN_PARAM as HIDDEN_PARAM
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
import enum
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class _HiddenParam(enum.Enum):
    token = 0

HIDDEN_PARAM = _HiddenParam.token

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> Any: ...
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
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_ids.py`:

```py
import pytest

# error: [invalid-parametrize] "`ids` gives 1 id for 2 value sets"
@pytest.mark.parametrize("x", [1, 2], ids=["a"])
def test_short(x) -> None: ...

# error: [invalid-parametrize] "`pytest.HIDDEN_PARAM` hides the id of more than one value set"
@pytest.mark.parametrize("x", [1, 2], ids=[pytest.HIDDEN_PARAM, pytest.HIDDEN_PARAM])
def test_hidden(x) -> None: ...

# error: [invalid-parametrize] "hides the id of more than one value set"
@pytest.mark.parametrize("x", [pytest.param(1, id=pytest.HIDDEN_PARAM), 2], ids=[None, pytest.HIDDEN_PARAM])
def test_hidden_param(x) -> None: ...

# ok
@pytest.mark.parametrize("x", [1, 2], ids=[])
def test_none(x) -> None: ...

# ok
@pytest.mark.parametrize("x", [], ids=["only"])
def test_empty(x) -> None: ...

# ok
@pytest.mark.parametrize("x", [1, 2], ids=[pytest.HIDDEN_PARAM, "b"])
def test_hidden_once(x) -> None: ...
```

`ids` code builds is not read:

`test_built_ids.py`:

```py
import pytest

def make() -> list[str]:
    return ["a", "b"]

IDS = make()

# ok
@pytest.mark.parametrize("x", [1, 2], ids=IDS)
def test_built(x) -> None: ...
```

### `indirect`

`indirect` names only names the mark passes, a string by its characters:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import HIDDEN_PARAM as HIDDEN_PARAM
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
import enum
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class _HiddenParam(enum.Enum):
    token = 0

HIDDEN_PARAM = _HiddenParam.token

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> Any: ...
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
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_indirect.py`:

```py
import pytest

@pytest.fixture
def x(request):
    return request.param

# error: [invalid-parametrize] "`indirect` names `y`, which this mark does not pass"
@pytest.mark.parametrize("x", [1], indirect=["y"])
def test_other(x) -> None: ...

# error: [invalid-parametrize] "`indirect` names `y`, which this mark does not pass"
@pytest.mark.parametrize("x", [1], indirect="xy")
def test_characters(x) -> None: ...

# ok
@pytest.mark.parametrize("x", [1], indirect="x")
def test_string(x) -> None: ...

# ok
@pytest.mark.parametrize("x, y", [(1, 2)], indirect=["x"])
def test_some(x, y) -> None: ...
```

### `pytest.param`

From pytest 8.4, `pytest.param` refuses a `usefixtures` mark as the module is imported:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import HIDDEN_PARAM as HIDDEN_PARAM
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
import enum
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class _HiddenParam(enum.Enum):
    token = 0

HIDDEN_PARAM = _HiddenParam.token

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> Any: ...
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
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_param.py`:

```py
import pytest

# error: [invalid-parametrize] "`pytest.param` cannot add a `usefixtures` mark"
@pytest.mark.parametrize("x", [pytest.param(1, marks=pytest.mark.usefixtures("tmp_path"))])
def test_usefixtures(x) -> None: ...

# ok
@pytest.mark.parametrize("x", [pytest.param(1, marks=[pytest.mark.skip]), pytest.param(2, id=None)])
def test_other_marks(x) -> None: ...
```

### What may change the marks before pytest applies them

pytest applies a test's marks as they are once its `pytest_generate_tests` hooks have run, so a hook
that may reach the test's item, `metafunc.definition`, may change them first, as may anything that
reaches a test's `pytestmark`, or a mark through a name that holds it. Nothing is reported then:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import HIDDEN_PARAM as HIDDEN_PARAM
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
import enum
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class _HiddenParam(enum.Enum):
    token = 0

HIDDEN_PARAM = _HiddenParam.token

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> Any: ...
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
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_hook_reads.py`:

```py
import pytest

def pytest_generate_tests(metafunc):
    metafunc.definition.own_markers.clear()

# ok
@pytest.mark.parametrize("x", [1, 2], ids=["a"])
def test_cleared_by_hook(x) -> None: ...
```

`test_cleared.py`:

```py
import pytest

# ok
@pytest.mark.parametrize("x", [1, 2], ids=["a"])
def test_cleared(x) -> None: ...

test_cleared.pytestmark.clear()  # error: [missing-attribute]
```

`test_held.py`:

```py
import pytest

held = pytest.mark.parametrize("x", [1, 2], ids=["a"])

# ok
@held
def test_held(x) -> None: ...
```

A hook that reads no more of `metafunc` than `fixturenames` leaves the marks alone:

`appended/conftest.py`:

```py
def pytest_generate_tests(metafunc):
    metafunc.fixturenames.append("added")
```

`appended/test_appended.py`:

```py
import pytest

# error: [invalid-parametrize] "`ids` gives 1 id for 2 value sets"
@pytest.mark.parametrize("x", [1, 2], ids=["a"])
def test_appended(x) -> None: ...
```

Code that reaches no test, class or module object leaves the marks alone, whatever it reaches
through `getattr` or `__dict__`:

`test_unrelated.py`:

```py
import pytest

class Settings:
    value = 1

    def __init__(self) -> None:
        self.__dict__["other"] = 2

def read(settings: Settings) -> int:
    return getattr(settings, "value")

# error: [invalid-parametrize] "`test_unrelated` uses no argument `missing` to parametrize"
@pytest.mark.parametrize("missing", [1])
def test_unrelated() -> None: ...
```

A hook that only reads a mark other than `parametrize` off the test's item leaves the marks alone:

`reading/conftest.py`:

```py
def pytest_generate_tests(metafunc):
    if metafunc.definition.get_closest_marker("slow"):
        pass
```

`reading/test_reading.py`:

```py
import pytest

# error: [invalid-parametrize] "`test_reading` uses no argument `missing` to parametrize"
@pytest.mark.parametrize("missing", [1])
def test_reading() -> None: ...
```

pytest parametrizes no generator test: from pytest 8.4 it refuses one, and before it leaves one out:

`test_generator.py`:

```py
import pytest

# ok
@pytest.mark.parametrize("x", [1, 2], ids=["a"])
def test_generator(x):
    yield x
```

A test is read where pytest collects it, under any name:

`test_alias.py`:

```py
import pytest

# error: [invalid-parametrize] "parametrize value set has 1 value, but 2 names were given"
@pytest.mark.parametrize("a, b", [(1,)])
def _implementation(a, b) -> None: ...

test_alias = _implementation
```

### What pytest may not collect

What pytest may not collect, or may collect in its own way, raises nothing: a class a falsy
`__test__` leaves out, a module whose import may skip, and a module a `conftest.py`'s
`pytest_pycollect_makeitem` may make other items of:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import HIDDEN_PARAM as HIDDEN_PARAM
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param
from _pytest.outcomes import importorskip as importorskip

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/outcomes.pyi`:

```pyi
def importorskip(modname: str) -> object: ...
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
import enum
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class _HiddenParam(enum.Enum):
    token = 0

HIDDEN_PARAM = _HiddenParam.token

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> Any: ...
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
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_left_out.py`:

```py
import pytest

class TestLeftOut:
    # ok
    @pytest.mark.parametrize("x", [1, 2], ids=["a"])
    def test_left_out(self, x) -> None: ...

TestLeftOut.__test__ = False  # error: [missing-attribute]
```

`test_skipped.py`:

```py
import pytest

pytest.importorskip("not_installed")

# ok
@pytest.mark.parametrize("x", [1, 2], ids=["a"])
def test_skipped(x) -> None: ...
```

`made/conftest.py`:

```py
def pytest_pycollect_makeitem(collector, name, obj):
    return None
```

`made/test_made.py`:

```py
import pytest

# ok
@pytest.mark.parametrize("x", [1, 2], ids=["a"])
def test_made(x) -> None: ...
```

### The marks of a module

The module's `pytestmark` is applied to every test it collects:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import HIDDEN_PARAM as HIDDEN_PARAM
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
import enum
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class _HiddenParam(enum.Enum):
    token = 0

HIDDEN_PARAM = _HiddenParam.token

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> Any: ...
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
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_module.py`:

```py
import pytest

pytestmark = [
    # error: [invalid-parametrize] "`ids` gives 3 ids for 2 value sets"
    pytest.mark.parametrize("x", [1, 2], ids=["a", "b", "c"])
]

def test_marked(x) -> None: ...
```

### A mark made by `with_args`

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import HIDDEN_PARAM as HIDDEN_PARAM
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
import enum
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class _HiddenParam(enum.Enum):
    token = 0

HIDDEN_PARAM = _HiddenParam.token

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> Any: ...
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
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_with_args.py`:

```py
import pytest

# error: [invalid-parametrize] "`ids` gives 1 id for 2 value sets"
@pytest.mark.parametrize.with_args("x", [1, 2], ids=["a"])
def test_with_args(x) -> None: ...
```

### What the configuration refuses

pytest refuses two value sets given one id under `strict_parametrization_ids`, a string value too
long for an id it makes under `parametrize_long_str_id_strategy = disallow`, and a mark with no
value sets under `empty_parameter_set_mark = fail_at_collect`:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import HIDDEN_PARAM as HIDDEN_PARAM
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
import enum
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class _HiddenParam(enum.Enum):
    token = 0

HIDDEN_PARAM = _HiddenParam.token

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> Any: ...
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
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`pytest.ini`:

```text
[pytest]
strict_parametrization_ids = true
parametrize_long_str_id_strategy = disallow
empty_parameter_set_mark = fail_at_collect
```

`test_configured.py`:

```py
import pytest

LONG = "a" * 101

# error: [invalid-parametrize] "value sets 0 and 1 are given the same id `1`, which `strict_parametrization_ids` refuses"
@pytest.mark.parametrize("x", [1, 1])
def test_duplicate(x) -> None: ...

# error: [invalid-parametrize] "the value of `x` in value set 0 is too long for an id"
@pytest.mark.parametrize("x", [LONG])
def test_long(x) -> None: ...

# error: [invalid-parametrize] "parametrize is given no value sets"
@pytest.mark.parametrize("x", [])
def test_empty(x) -> None: ...

# ok
@pytest.mark.parametrize("x", [LONG, 1], ids=["long", "one"])
def test_named(x) -> None: ...
```

### A hook that may give the ids leaves duplicates unreported

A `pytest_make_parametrize_id` hook may tell two value sets apart:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import HIDDEN_PARAM as HIDDEN_PARAM
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
import enum
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class _HiddenParam(enum.Enum):
    token = 0

HIDDEN_PARAM = _HiddenParam.token

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> Any: ...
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
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`pytest.ini`:

```text
[pytest]
strict_parametrization_ids = true
```

`conftest.py`:

```py
def pytest_make_parametrize_id(config, val, argname):
    return None
```

`test_hooked.py`:

```py
import pytest

# ok
@pytest.mark.parametrize("x", [1, 1])
def test_duplicate(x) -> None: ...
```

### A `.by` test module

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import HIDDEN_PARAM as HIDDEN_PARAM
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
import enum
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class _HiddenParam(enum.Enum):
    token = 0

HIDDEN_PARAM = _HiddenParam.token

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> Any: ...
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
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_based.by`:

```by
import pytest

# error: [invalid-parametrize] "`ids` gives 1 id for 2 value sets"
@pytest.mark.parametrize("x", [1, 2], ids=["a"])
def test_ids(x: int): ...
```

### Before pytest 8.4

Before pytest 9.1 one name with a comma after it takes each value set whole, and before pytest 8.4
`pytest.param` takes a `usefixtures` mark:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import HIDDEN_PARAM as HIDDEN_PARAM
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (8, 3, 0)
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
import enum
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class _HiddenParam(enum.Enum):
    token = 0

HIDDEN_PARAM = _HiddenParam.token

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> Any: ...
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
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_older.py`:

```py
import pytest

# ok
@pytest.mark.parametrize("x,", [1])
def test_comma(x) -> None: ...

# ok
@pytest.mark.parametrize("x", [pytest.param(1, marks=pytest.mark.usefixtures("tmp_path"))])
def test_usefixtures(x) -> None: ...
```

## A mark applied to a fixture

### pytest 9 refuses it

A mark does nothing to a fixture, and from pytest 9 importing the module fails, above
`@pytest.fixture` or below it:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import HIDDEN_PARAM as HIDDEN_PARAM
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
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
import enum
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class _HiddenParam(enum.Enum):
    token = 0

HIDDEN_PARAM = _HiddenParam.token

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> Any: ...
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
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`conftest.py`:

```py
import pytest

@pytest.fixture
def base() -> int:
    return 1

# snapshot
@pytest.mark.usefixtures("base")
@pytest.fixture
def above() -> int:
    return 1
```

```snapshot
error[marked-fixture]: the mark `usefixtures` cannot be applied to the fixture `above`
 --> src/conftest.py:8:1
  |
8 | @pytest.mark.usefixtures("base")
  | ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
```

`test_fixtures.py`:

```py
import pytest

@pytest.fixture(scope="module")
# error: [marked-fixture] "the mark `skip` cannot be applied to the fixture `below`"
@pytest.mark.skip
def below() -> int:
    return 1

class TestFixtures:
    # error: [marked-fixture] "the mark `slow` cannot be applied to the fixture `method`"
    @pytest.mark.slow
    @pytest.fixture
    def method(self) -> int:
        return 1

# ok
@pytest.mark.skip
def test_marked(below) -> None: ...
```

Two marks below `@pytest.fixture` are one error, and a fixture that does not exist at runtime raises
none:

`test_two_marks.py`:

```py
from typing import TYPE_CHECKING

import pytest

@pytest.fixture
# error: [marked-fixture] "the mark `skip` cannot be applied to the fixture `twice`"
@pytest.mark.skip
@pytest.mark.xfail
def twice() -> int:
    return 1

if TYPE_CHECKING:
    # ok
    @pytest.mark.skip
    @pytest.fixture
    def typed() -> int:
        return 1
```

`typing.final` gives back what it is given, so the mark reaches the fixture past it:

`test_final.py`:

```py
from typing import final

import pytest

class TestFinal:
    # error: [marked-fixture] "the mark `skip` cannot be applied to the fixture `above`"
    @pytest.mark.skip
    @final
    @pytest.fixture
    def above(self) -> int:
        return 1

    @pytest.fixture
    @final
    # error: [marked-fixture] "the mark `skip` cannot be applied to the fixture `below`"
    @pytest.mark.skip
    def below(self) -> int:
        return 1
```

A mark called with a function alone applies itself to that function and returns it, so it applies
nothing to the fixture:

`test_passed_through.py`:

```py
import pytest

def passthrough(function):
    return function

# ok
@pytest.mark.slow(passthrough)
@pytest.fixture
def passed() -> int:
    return 1
```

Another decorator between the mark and `@pytest.fixture` may hand the mark something else:

`test_wrapped.py`:

```py
import pytest
from _pytest.fixtures import FixtureFunctionDefinition

def wrap(fixture: FixtureFunctionDefinition) -> FixtureFunctionDefinition:
    return fixture

# ok
@pytest.mark.skip
@wrap
@pytest.fixture
def wrapped() -> int:
    return 1
```

### pytest 8 warns

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import HIDDEN_PARAM as HIDDEN_PARAM
from _pytest.mark.structures import MarkGenerator as MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (8, 4, 0)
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
import enum
from typing import Any, Callable, TypeVar, overload

F = TypeVar("F", bound=Callable[..., Any])

class _HiddenParam(enum.Enum):
    token = 0

HIDDEN_PARAM = _HiddenParam.token

class MarkDecorator:
    @overload
    def __call__(self, function: F) -> F: ...
    @overload
    def __call__(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...
    def with_args(self, *args: Any, **kwargs: Any) -> MarkDecorator: ...

class MarkGenerator:
    def __getattr__(self, name: str) -> MarkDecorator: ...

def param(*values: object, marks: Any = (), id: Any = None) -> Any: ...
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
    function: Callable[..., Any], *, scope: str = ..., params: Any = None, name: str | None = None
) -> FixtureFunctionDefinition: ...
@overload
def fixture(function: None = ..., *, scope: str = ..., params: Any = None, name: str | None = None) -> FixtureFunctionMarker: ...
```

`test_older.py`:

```py
import pytest

# ok
@pytest.mark.usefixtures("tmp_path")
@pytest.fixture
def above() -> int:
    return 1
```

## A mark pytest refuses by its name

A mark is any attribute of `pytest.mark`, which `MarkGenerator.__getattr__` makes a mark of. Once
pytest is configured, before it imports a test module, it refuses a mark no marker is registered for
under strict markers, which fails the import, so pytest collects none of the module's tests.

### Under strict markers

The markers are pytest's own, which its plugins register as they are configured, those of the
`markers` option, and those the hooks of the plugins and `conftest.py` files a run may load
register:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ("skipping",)
builtin_plugins = {*default_plugins, "pytester"}

class Config:
    def addinivalue_line(self, name: str, line: str) -> None: ...

class PytestPluginManager:
    def pytest_configure(self, config: Config) -> None:
        config.addinivalue_line("markers", "tryfirst: call the hook first")
```

`/.venv/<path-to-site-packages>/_pytest/skipping.py`:

```py
from _pytest.config import Config

def pytest_configure(config: Config) -> None:
    config.addinivalue_line("markers", "skip(reason=None): skip the test")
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
strict_markers = true
markers = ["slow: tests that take long"]
```

`conftest.py`:

```py
def pytest_configure(config):
    config.addinivalue_line("markers", "network: tests that reach the network")
```

`test_registered.py`:

```py
import pytest

# ok
@pytest.mark.slow
def test_slow() -> None: ...

# ok
@pytest.mark.network
def test_network() -> None: ...

# ok
@pytest.mark.skip
def test_skipped() -> None: ...

# ok
@pytest.mark.tryfirst
def test_first() -> None: ...
```

`test_unregistered.py`:

```py
import pytest

# snapshot
@pytest.mark.slo
def test_typo() -> None: ...
```

```snapshot
error[unknown-mark]: `slo` is not a registered marker, which `strict_markers` refuses
 --> src/test_unregistered.py:4:14
  |
4 | @pytest.mark.slo
  |              ^^^
```

A mark is refused wherever importing the module makes it: a mark a variable holds, `pytestmark`, a
class's decorator, or a method's:

`test_made.py`:

```py
from pytest import mark

# error: [unknown-mark] "`held` is not a registered marker, which `strict_markers` refuses"
held = mark.held

# error: [unknown-mark] "`module_wide` is not a registered marker, which `strict_markers` refuses"
pytestmark = [mark.module_wide]

# error: [unknown-mark] "`on_class` is not a registered marker, which `strict_markers` refuses"
@mark.on_class
class TestGrouped:
    # error: [unknown-mark] "`on_method` is not a registered marker, which `strict_markers` refuses"
    @mark.on_method
    def test_method(self) -> None: ...
```

A mark made only once the module is imported, or that only some imports make, is not reported:

`test_not_at_import.py`:

```py
import sys

import pytest

def test_body() -> None:
    # ok
    pytest.mark.in_body

if sys.platform == "linux":
    # ok
    @pytest.mark.on_linux
    def test_linux() -> None: ...
```

A misspelling of `parametrize` is refused whatever the options say, and so is a name that starts
with `_`, which `MarkGenerator` refuses before anything else:

`test_misspelled.py`:

```py
import pytest

# error: [unknown-mark] "`parameterize` is not a registered marker, and pytest takes it for a misspelling of `parametrize`"
@pytest.mark.parameterize
def test_misspelled() -> None: ...

# error: [unknown-mark] "a mark's name cannot start with `_`"
@pytest.mark._private
def test_private() -> None: ...
```

### A `conftest.py` of another directory registers markers for every module

A run that collects `a/` before `b/` registers `network` before it imports `b/test_b.py`, so the
mark is not refused there:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`a/conftest.py`:

```py
def pytest_configure(config):
    config.addinivalue_line("markers", "network: tests that reach the network")
```

`b/test_b.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...

# error: [unknown-mark] "`database` is not a registered marker, which `strict_markers` refuses"
@pytest.mark.database
def test_database() -> None: ...
```

### A registration that is not read

A hook that hands the configuration to a function with no source to read may register any marker, so
no mark is refused for its name:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/markers_lib.pyi`:

```pyi
def register(config: object) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
import markers_lib

def pytest_configure(config):
    markers_lib.register(config)
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.anything
def test_anything() -> None: ...
```

### A function the configuration is handed to is read in turn

A function of the project the configuration is handed to is read too, and so is a line a name holds.
what holds the configuration is read by its type, which pytest's hook specification gives an
unannotated hook parameter:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
LINE = "network: tests that reach the network"

def register(config):
    config.addinivalue_line("markers", LINE)

def pytest_configure(config):
    register(config)
```

`test_read.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...

# error: [unknown-mark] "`database` is not a registered marker, which `strict_markers` refuses"
@pytest.mark.database
def test_database() -> None: ...
```

### Uses of the configuration whose effect is not read

Every use of what holds the configuration is read, and one whose effect is not leaves the markers
unknown, so no mark is refused for its name.

#### A bound `addinivalue_line` used as a value

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
def pytest_configure(config):
    add = config.addinivalue_line  # error: [unreadable-naming-pattern]
    add("markers", "network: tests that reach the network")
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### The configuration handed to a builtin that may call its methods

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
def pytest_configure(config):
    getattr(config, "addinivalue_line")("markers", "network: tests that reach the network")  # error: [unreadable-naming-pattern]
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### The list `getini("markers")` returns, which holds the registered lines

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
def pytest_configure(config):
    config.getini("markers").append("network: tests that reach the network")
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### A function of the standard library handed a bound method of it

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
import functools

def pytest_configure(config):
    # error: [unreadable-naming-pattern]
    functools.partial(config.addinivalue_line, "markers")("network: tests that reach the network")
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### A global the configuration is stored in, which any code may read

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
_config = None

def register():
    if _config is not None:
        _config.addinivalue_line("markers", "network: tests that reach the network")

def pytest_configure(config):
    global _config
    _config = config
    register()
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### A container the configuration is put in

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
def register(config):
    config.addinivalue_line("markers", "network: tests that reach the network")

def pytest_configure(config):
    for each in [config]:
        register(each)
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### A class whose constructor the checker makes up, as a dataclass's is

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
from dataclasses import dataclass

from _pytest.config import Config

@dataclass
class Registrar:
    config: Config

    def __post_init__(self) -> None:
        self.config.addinivalue_line("markers", "network: tests that reach the network")

def pytest_configure(config):
    Registrar(config)
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### A plugin the plugin manager loads by its name, whose hooks are not read

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
def pytest_configure(config):
    config.pluginmanager.import_plugin("network_markers")
```

`network_markers.py`:

```py
def pytest_configure(config):
    config.addinivalue_line("markers", "network: tests that reach the network")
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### An attribute of an instance the configuration is stored in, by a method

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
class Holder:
    def bind(self, config):
        self.config = config

    def register(self):
        self.config.addinivalue_line("markers", "network: tests that reach the network")

def pytest_configure(config):
    holder = Holder()
    holder.bind(config)
    holder.register()
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### An attribute of a class the configuration is stored in, by a class method

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
class Holder:
    config = None

    @classmethod
    def bind(cls, config):
        cls.config = config

def pytest_configure(config):
    Holder.bind(config)
    if Holder.config is not None:
        Holder.config.addinivalue_line("markers", "network: tests that reach the network")
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### An instance of a subclass a base class's `__init__` stores the configuration in

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
class Base:
    def __init__(self, config):
        self.config = config

class Registrar(Base):
    def register(self):
        self.config.addinivalue_line("markers", "network: tests that reach the network")

def make(kind: type[Base], config) -> Base:
    return kind(config)

def pytest_configure(config):
    registrar = make(Registrar, config)
    if isinstance(registrar, Registrar):
        registrar.register()
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### The plugins the plugin manager hands out, the configuration among them

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
def pytest_configure(config):
    for plugin in config.pluginmanager.get_plugins():
        if hasattr(plugin, "getini"):
            plugin.getini("markers").append("network: tests that reach the network")
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### A plugin pytest passes `pytest_plugin_registered`, which may be the configuration

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
def pytest_plugin_registered(plugin, plugin_name):
    if plugin_name == "pytestconfig":
        # error: [unreadable-naming-pattern]
        getattr(plugin, "addinivalue_line")("markers", "network: tests that reach the network")
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### A method of pytest's `Config` called on the configuration

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
import pytest

def pytest_configure(config):
    pytest.Config.addinivalue_line(config, "markers", "network: tests that reach the network")
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### The private state of the configuration

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
def pytest_configure(config):
    config._inicache["markers"].append("network: tests that reach the network")
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### The private state of `pytest.mark`, which it checks a mark's name against

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
import pytest

def pytest_configure(config):
    pytest.mark._markers.add("network")
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### An option the parser declares as `markers`, with a default of its own

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
def pytest_addoption(parser):
    parser.addini("markers", "markers", type="linelist", default=["network: tests that reach the network"])
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### The configuration another instance holds

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
class Holder:
    def __init__(self, config):
        self.config = config

    def register(self, other):
        other.config.getini("markers").append("network: tests that reach the network")

def pytest_configure(config):
    holder = Holder(config)
    holder.register(holder)
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### The parser the configuration keeps

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
def pytest_configure(config):
    config._parser.addini("markers", "markers", type="linelist", default=["network: tests that reach the network"])
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### A plugin a method of a class registers

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
class Registrar:
    def pytest_configure(self, config):
        config.addinivalue_line("markers", "network: tests that reach the network")

class Helper:
    def __init__(self, config):
        self.config = config

    def register(self):
        self.config.pluginmanager.register(Registrar())

def pytest_configure(config):
    Helper(config).register()
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### A plugin a factory makes, which may be of a subclass

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
class Base:
    pass

class Registrar(Base):
    def pytest_configure(self, config):
        config.addinivalue_line("markers", "network: tests that reach the network")

def make() -> Base:
    return Registrar()

def pytest_configure(config):
    config.pluginmanager.register(make())
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### A plugin whose hooks are attributes of the instance

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
class Registrar:
    def __init__(self):
        self.pytest_configure = lambda config: config.addinivalue_line("markers", "network: tests that reach the network")

def pytest_configure(config):
    config.pluginmanager.register(Registrar())
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### A plugin manager of another project, whose hooks are not pytest's

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
import pluggy

def pytest_configure(config):
    manager = pluggy.PluginManager("mine")
    manager.hook.mine_configure(config=config)
```

`/.venv/<path-to-site-packages>/pluggy/__init__.py`:

```py
from typing import Any

class PluginManager:
    hook: Any
    def __init__(self, project_name: str) -> None: ...
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

#### A hook a plugin specifies, which may be passed the configuration

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
import network_hooks

def pytest_addhooks(pluginmanager):
    pluginmanager.add_hookspecs(network_hooks)

def pytest_configure(config):
    config.hook.pytest_network(cfg=config)

def pytest_network(cfg):
    cfg.getini("markers").append("network: tests that reach the network")
```

`network_hooks.py`:

```py
def pytest_network(cfg): ...
```

`test_open.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

### What holds the configuration is followed

A hook parameter pytest passes the configuration holds it whatever its annotation says, and so does
a value that may be a `Config`. a `__new__` it is handed to is read as an `__init__` is, a plugin a
hook registers as an instance it constructs has its hooks read, those of a plugin it registers in
turn among them, and a use whose effect is known, such as another option of the parser or the
configuration, a plugin asked for by another name, or a hook of pytest's called through the
configuration, leaves the markers known:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
from typing import Any

from _pytest.config import Config

class Nested:
    def pytest_configure(self, config):
        config.addinivalue_line("markers", "registered: registered by a plugin a plugin registers")

class Registered:
    def pytest_configure(self, config):
        config.pluginmanager.register(Nested())

class Constructed:
    def __new__(cls, config):
        config.addinivalue_line("markers", "constructed: registered by `__new__`")
        return super().__new__(cls)

def register(config: Config | None):
    if config is not None:
        config.addinivalue_line("markers", "handed: registered by a function handed the configuration")

def pytest_addoption(parser):
    parser.addini("network_timeout", "how long a test may wait for the network")

def pytest_configure(config: Any):
    config.pluginmanager.register(Registered())
    Constructed(config)
    register(config if config else None)
    config.getini("network_timeout")
    config.pluginmanager.getplugin("terminalreporter")
    config.hook.pytest_unconfigure(config=config)
```

`test_followed.py`:

```py
import pytest

# ok
@pytest.mark.registered
def test_registered() -> None: ...

# ok
@pytest.mark.constructed
def test_constructed() -> None: ...

# ok
@pytest.mark.handed
def test_handed() -> None: ...

# error: [unknown-mark] "`database` is not a registered marker, which `strict_markers` refuses"
@pytest.mark.database
def test_database() -> None: ...
```

### A module pytest imports before it is configured

pytest checks a mark only once it is configured. a module it imports before, as a plugin, or that a
plugin, a `conftest.py` or a package holding one imports, makes its marks unchecked, and pytest's
import of it later finds it imported:

#### A module a `conftest.py` names in `pytest_plugins`

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
pytest_plugins = ["test_early"]
```

`test_early.py`:

```py
import pytest

# ok
@pytest.mark.early
def test_early() -> None: ...
```

#### A module a package's `__init__.py` imports, as importing a `conftest.py` in it does

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`pkg/__init__.py`:

```py
from . import test_early
```

`pkg/conftest.py`:

```py
```

`pkg/test_early.py`:

```py
import pytest

# ok
@pytest.mark.early
def test_early() -> None: ...
```

#### A module a `conftest.py` may import by a name only known as it runs

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`conftest.py`:

```py
import importlib

importlib.import_module("test_" + "early")
```

`test_early.py`:

```py
import pytest

# ok
@pytest.mark.early
def test_early() -> None: ...
```

#### A module an `__init__.py` may import through an import that does not resolve

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`__init__.py`:

```py
from . import test_early  # error: [import-not-found]
```

`conftest.py`:

```py
```

`test_early.py`:

```py
import pytest

# ok
@pytest.mark.early
def test_early() -> None: ...
```

### `--confcutdir` may load a `conftest.py` above the configuration

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
addopts = --strict-markers --confcutdir=..
```

`test_cut.py`:

```py
import pytest

# ok
@pytest.mark.network
def test_network() -> None: ...
```

### Without strict markers pytest only warns

pytest warns of an unregistered mark with a `PytestUnknownMarkWarning`, which is not reported. a
warning filter may make the warning an error, which fails the import, but whether one does depends
on every change of the filters made before the import, by a hook, a module the import runs or a
package any of them imports, which is not read:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
filterwarnings =
    error::pytest.PytestUnknownMarkWarning
```

`test_warned.py`:

```py
import pytest

# ok
@pytest.mark.slo
def test_typo() -> None: ...
```

### Before pytest 9.0 a hook may write the options

pytest 8 reads strict markers from the options of the command line, which a hook may write:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (8, 4, 2)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
addopts = --strict-markers
```

`conftest.py`:

```py
def pytest_configure(config):
    config.option.strict_markers = False
```

`test_written.py`:

```py
import pytest

# ok
@pytest.mark.slo
def test_typo() -> None: ...
```

### Before pytest 9.0 a hook may change the arguments

pytest 8 reads strict markers from the arguments `addopts` gives, which a plugin's
`pytest_load_initial_conftests` may change before pytest reads them:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (8, 4, 2)
```

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
from typing import Any

default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}

class PytestPluginManager:
    hook: Any
    def register(self, plugin: object, name: str | None = None) -> str | None: ...
    def get_plugins(self) -> set[Any]: ...
    def getplugin(self, name: str) -> Any: ...
    def import_plugin(self, modname: str) -> None: ...
    def add_hookspecs(self, module_or_class: object) -> None: ...

class Config:
    pluginmanager: PytestPluginManager
    hook: Any
    option: Any
    _inicache: dict[str, Any]
    _parser: Any
    def addinivalue_line(self, name: str, line: str) -> None: ...
    def getini(self, name: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/_pytest/hookspec.py`:

```py
from _pytest.config import Config, PytestPluginManager
from _pytest.config.argparsing import Parser

def pytest_configure(config: Config) -> None: ...
def pytest_addoption(parser: Parser, pluginmanager: PytestPluginManager) -> None: ...
def pytest_addhooks(pluginmanager: PytestPluginManager) -> None: ...
def pytest_plugin_registered(plugin: object, plugin_name: str, manager: PytestPluginManager) -> None: ...
def pytest_load_initial_conftests(early_config: Config, parser: Parser, args: list[str]) -> None: ...
```

`/.venv/<path-to-site-packages>/_pytest/config/argparsing.py`:

```py
from typing import Any

class Parser:
    def addini(self, name: str, help: str, type: str | None = None, default: Any = None) -> None: ...
    def addoption(self, *names: str, **attrs: Any) -> None: ...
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
addopts = --strict-markers -p plugin
```

`plugin.py`:

```py
def pytest_load_initial_conftests(early_config, parser, args):
    args.remove("--strict-markers")
```

`test_written.py`:

```py
import pytest

# ok
@pytest.mark.slo
def test_typo() -> None: ...
```

### A `MarkGenerator` the project makes

pytest checks only the marks of its own `pytest.mark`, which it configures:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
```

`test_own_generator.py`:

```py
from _pytest.mark.structures import MarkGenerator

made = MarkGenerator()

# ok
@made.slo
def test_typo() -> None: ...
```

### Before pytest 9.0 the options do not decide

pytest 8 reads neither the `strict_markers` option nor `strict`, and only warns:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (8, 4, 2)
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
strict_markers = true
strict = true
```

`test_options.py`:

```py
import pytest

# ok
@pytest.mark.slo
def test_typo() -> None: ...
```

### Before pytest 9.0 `--strict-markers` and `--strict` decide

pytest 8 refuses an unregistered mark under either flag of `addopts`, and checks strict markers
before a misspelling of `parametrize`:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (8, 4, 2)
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
addopts = --strict
```

`test_flag.py`:

```py
import pytest

# error: [unknown-mark] "`slo` is not a registered marker, which `--strict` refuses"
@pytest.mark.slo
def test_typo() -> None: ...

# error: [unknown-mark] "`parametrise` is not a registered marker, which `--strict` refuses"
@pytest.mark.parametrise
def test_misspelled() -> None: ...
```

### pytest 9.0 applies neither the flags of `addopts` nor its `-o`

pytest 9.0 reads the `strict_markers` option, but the flags and `-o` arguments of `addopts` set it
only from pytest 9.1:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 1)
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
addopts = --strict-markers -o strict=true
```

`test_flag.py`:

```py
import pytest

# ok
@pytest.mark.slo
def test_typo() -> None: ...
```

### pytest 9.0 reads the options of native toml configuration

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 1)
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.toml`:

```toml
[pytest]
strict = true
markers = ["slow: tests that take long"]
```

`test_option.py`:

```py
import pytest

# ok
@pytest.mark.slow
def test_slow() -> None: ...

# error: [unknown-mark] "`slo` is not a registered marker, which `strict` refuses"
@pytest.mark.slo
def test_typo() -> None: ...
```

### A `.by` test module

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/pytest/__init__.pyi`:

```pyi
from _pytest.config import Config
from _pytest.mark.structures import MARK_GEN as mark
from _pytest.mark.structures import MarkGenerator

__all__ = ["Config", "MarkGenerator", "mark"]
```

`/.venv/<path-to-site-packages>/_pytest/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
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
    _markers: set[str]
    def __getattr__(self, name: str) -> MarkDecorator: ...

MARK_GEN = MarkGenerator()
```

`pytest.ini`:

```text
[pytest]
addopts = --strict-markers
markers =
    slow: tests that take long
```

`test_based.by`:

```by
import pytest

# ok
@pytest.mark.slow
def test_slow(): ...

# error: [unknown-mark] "`slo` is not a registered marker, which `strict_markers` refuses"
@pytest.mark.slo
def test_typo(): ...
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

### A plugin's fixture is found by the name its decorator gives, however the plugin holds it

A fixture is requested by the name its decorator gives it, which the plugin may bind under another:
an import, a re-export, a star import or an alias of the fixture, or a decorator whose `name` is not
written as a string.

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

`/.venv/<path-to-site-packages>/pytest_naming/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/pytest_naming/fixtures.py`:

```py
import pytest

NAME = "computed_elsewhere"

@pytest.fixture(name="imported")
def make_imported() -> int:
    return 1

@pytest.fixture(name="reexported")
def make_reexported() -> str:
    return ""

@pytest.fixture(name=NAME)
def make_computed_elsewhere() -> bytes:
    return b""
```

`/.venv/<path-to-site-packages>/pytest_naming/reexport.py`:

```py
from pytest_naming.fixtures import make_reexported as again
```

`/.venv/<path-to-site-packages>/pytest_naming/starred.py`:

```py
import pytest

@pytest.fixture(name="starred")
def make_starred() -> set[int]:
    return set()
```

`/.venv/<path-to-site-packages>/pytest_naming/plugin.py`:

```py
import pytest
from pytest_naming.fixtures import make_imported as imported_here, make_computed_elsewhere
from pytest_naming.reexport import again
from pytest_naming.starred import *

NAME = "computed"

@pytest.fixture(name=NAME)
def make_computed() -> list[int]:
    return []

@pytest.fixture(name=f"spelled")
def make_spelled() -> list[str]:
    return []

@pytest.fixture(name="literal")
def make_literal() -> dict[str, int]:
    return {}

alias = make_literal
```

`/.venv/<path-to-site-packages>/pytest_naming-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
naming = pytest_naming.plugin
```

`test_naming.py`:

```py
def test_it(imported, reexported, computed_elsewhere, starred, computed, spelled, literal) -> None:
    reveal_type(imported)  # revealed: int
    reveal_type(reexported)  # revealed: str
    reveal_type(computed_elsewhere)  # revealed: bytes
    reveal_type(starred)  # revealed: set[int]
    reveal_type(computed)  # revealed: list[int]
    reveal_type(spelled)  # revealed: list[str]
    reveal_type(literal)  # revealed: dict[str, int]

# error: [unknown-fixture] "No fixture named `imported_here` is defined"
def test_imported_as(imported_here) -> None: ...

# error: [unknown-fixture] "No fixture named `again` is defined"
def test_reexported_as(again) -> None: ...

# error: [unknown-fixture] "No fixture named `alias` is defined"
def test_alias(alias) -> None: ...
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

### A core plugin blocked by name and loaded again by `-p` under its module name

`-p no:legacypath` unregisters the core plugin `legacypath`, so the `LegacyTmpdirPlugin` its
`pytest_configure` registers is not, and `tmpdir` is missing. `-p _pytest.legacypath` loads the same
module again under its module name, which the block doesn't name, and its hooks register the plugin
there too:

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
default_plugins = ("tmpdir", "legacypath")
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/tmpdir.py`:

```py
import pytest

@pytest.fixture
def tmp_path() -> bytes:
    return b""
```

`/.venv/<path-to-site-packages>/_pytest/legacypath.py`:

```py
import pytest

class LegacyPath: ...

class LegacyTmpdirPlugin:
    @staticmethod
    @pytest.fixture
    def tmpdir() -> LegacyPath:
        return LegacyPath()
```

`pytest.ini`:

```text
[pytest]
addopts = -p no:legacypath -p _pytest.legacypath
```

`test_loaded.py`:

```py
def test_it(tmpdir) -> None:
    reveal_type(tmpdir)  # revealed: LegacyPath
```

### A core plugin blocked by name and loaded again by `pytest_plugins` under its module name

A `pytest_plugins` naming the module of a blocked core plugin loads it again in the same way:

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
default_plugins = ("tmpdir", "legacypath")
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/tmpdir.py`:

```py
import pytest

@pytest.fixture
def tmp_path() -> bytes:
    return b""
```

`/.venv/<path-to-site-packages>/_pytest/legacypath.py`:

```py
import pytest

class LegacyPath: ...

class LegacyTmpdirPlugin:
    @staticmethod
    @pytest.fixture
    def tmpdir() -> LegacyPath:
        return LegacyPath()
```

`pytest.ini`:

```text
[pytest]
addopts = -p no:legacypath
```

`conftest.py`:

```py
pytest_plugins = ["_pytest.legacypath"]
```

`test_named.py`:

```py
def test_it(tmpdir) -> None:
    reveal_type(tmpdir)  # revealed: LegacyPath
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

### `--noconftest` loads no `conftest.py`

Under `--noconftest` pytest loads no `conftest.py`, so their fixtures are not found, nor are those
of the plugins their `pytest_plugins` name:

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

`pytest.ini`:

```text
[pytest]
addopts = --noconftest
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
import pytest

pytest_plugins = ["fixtures.shared"]

@pytest.fixture
def from_root() -> int:
    return 1
```

`tests/conftest.py`:

```py
import pytest

@pytest.fixture
def from_tests() -> str:
    return ""
```

`tests/test_it.py`:

```py
def test_root(from_root) -> None:  # error: [unknown-fixture] "No fixture named `from_root` is defined"
    reveal_type(from_root)  # revealed: from_root@test_root

def test_tests(from_tests) -> None:  # error: [unknown-fixture] "No fixture named `from_tests` is defined"
    ...
def test_plugin(shared) -> None:  # error: [unknown-fixture] "No fixture named `shared` is defined"
    ...
```

### `--confcutdir` bounds the `conftest.py` files pytest loads

pytest loads no `conftest.py` in a directory above its `--confcutdir`, which is the configuration
file's directory unless `addopts` gives another. One further in leaves out the `conftest.py` files
between the two, and their plugins:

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

`pytest.ini`:

```text
[pytest]
addopts = --confcutdir=/src/tests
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
import pytest

pytest_plugins = ["fixtures.shared"]

@pytest.fixture
def from_root() -> int:
    return 1
```

`tests/conftest.py`:

```py
import pytest

@pytest.fixture
def from_tests() -> str:
    return ""
```

`tests/test_it.py`:

```py
def test_tests(from_tests) -> None:
    reveal_type(from_tests)  # revealed: str

def test_root(from_root) -> None:  # error: [unknown-fixture] "No fixture named `from_root` is defined"
    ...
def test_plugin(shared) -> None:  # error: [unknown-fixture] "No fixture named `shared` is defined"
    ...
```

### A `--confcutdir` further out loads the `conftest.py` files above the configuration

A `--confcutdir` above the configuration file's directory has pytest load the `conftest.py` files in
the directories between the two as well, and register their plugins:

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
import pytest

pytest_plugins = ["fixtures.shared"]

@pytest.fixture
def from_root() -> int:
    return 1
```

`project/pytest.ini`:

```text
[pytest]
addopts = --confcutdir=/
```

`project/tests/test_it.py`:

```py
def test_it(from_root, shared) -> None:
    reveal_type(from_root)  # revealed: int
    reveal_type(shared)  # revealed: bytes
```

### A relative `--confcutdir` depends on where pytest is run from

pytest resolves a relative `--confcutdir` against the directory it is run from, which nothing
records, so whether it loads any `conftest.py` is not known. Their fixtures are neither typed nor
reported, and neither are the names the plugins their `pytest_plugins` may register might provide:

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

`pytest.ini`:

```text
[pytest]
addopts = --confcutdir tests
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
import pytest

pytest_plugins = ["fixtures.shared"]

@pytest.fixture
def from_root() -> int:
    return 1
```

`tests/conftest.py`:

```py
import pytest

@pytest.fixture
def from_tests() -> str:
    return ""
```

`tests/test_it.py`:

```py
def test_it(from_root, from_tests, shared, anything) -> None:
    reveal_type(from_root)  # revealed: from_root@test_it
    reveal_type(from_tests)  # revealed: from_tests@test_it
    reveal_type(shared)  # revealed: shared@test_it
```

### `pytest_plugins` in a `conftest.py`

A `conftest.py` names further plugins in `pytest_plugins`:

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

### `pytest_plugins` names an entry point

From pytest 9.2, a name in `pytest_plugins` is an entry point's where one has it, as after `-p`:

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

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0)
```

`/.venv/<path-to-site-packages>/widgets/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/widgets/plugin.py`:

```py
import pytest

class Widget: ...

@pytest.fixture
def widget() -> Widget:
    return Widget()
```

`/.venv/<path-to-site-packages>/widgets-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
widgets = widgets.plugin
```

`pytest.ini`:

```text
[pytest]
addopts = --disable-plugin-autoload
```

`conftest.py`:

```py
pytest_plugins = ["widgets"]
```

`test_widgets.py`:

```py
from widgets.plugin import Widget

def test_it(widget, gadget) -> None:  # error: [unknown-fixture] "No fixture named `gadget` is defined"
    reveal_type(widget)  # revealed: Widget
```

### `pytest_plugins` names only modules before pytest 9.2

An earlier pytest imports the module of that name, which here declares no fixture:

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

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 1, 1)
```

`/.venv/<path-to-site-packages>/widgets/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/widgets/plugin.py`:

```py
import pytest

class Widget: ...

@pytest.fixture
def widget() -> Widget:
    return Widget()
```

`/.venv/<path-to-site-packages>/widgets-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
widgets = widgets.plugin
```

`pytest.ini`:

```text
[pytest]
addopts = --disable-plugin-autoload
```

`conftest.py`:

```py
pytest_plugins = ["widgets"]
```

`test_widgets.py`:

```py
def test_it(widget) -> None: ...  # error: [unknown-fixture] "No fixture named `widget` is defined"
```

### `pytest_plugins` names an entry point under a pytest of unknown version

Which of the two pytest loads is then not known, so no name is reported:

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

`/.venv/<path-to-site-packages>/widgets/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/widgets/plugin.py`:

```py
import pytest

class Widget: ...

@pytest.fixture
def widget() -> Widget:
    return Widget()
```

`/.venv/<path-to-site-packages>/widgets-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
widgets = widgets.plugin
```

`pytest.ini`:

```text
[pytest]
addopts = --disable-plugin-autoload
```

`conftest.py`:

```py
pytest_plugins = ["widgets"]
```

`test_widgets.py`:

```py
def test_it(widget, gadget) -> None: ...  # ok
```

### `pytest_plugins` names an entry point under a pre-release of pytest 9.2

A pre-release may have been made before the change, so which of the two it loads is not known:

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

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 2, 0, "rc1")
```

`/.venv/<path-to-site-packages>/widgets/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/widgets/plugin.py`:

```py
import pytest

class Widget: ...

@pytest.fixture
def widget() -> Widget:
    return Widget()
```

`/.venv/<path-to-site-packages>/widgets-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
widgets = widgets.plugin
```

`pytest.ini`:

```text
[pytest]
addopts = --disable-plugin-autoload
```

`conftest.py`:

```py
pytest_plugins = ["widgets"]
```

`test_widgets.py`:

```py
def test_it(widget, gadget) -> None: ...  # ok
```

### A plugin module of the project is read as a `conftest.py` is

A module of the project that `pytest_plugins` names is the project's own code, so a fixture it
declares without a return type provides what its body gives, as a `conftest.py`'s fixture does. A
fixture of the plugin module sees the plugins of the session, the module among them, so one asks for
another of the same module. A fixture the plugin module only imports from an installed module is
third-party code, whose body is not read:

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

`/.venv/<path-to-site-packages>/remote_fixtures.py`:

```py
import pytest

@pytest.fixture
def remote():
    return 1
```

`fixtures/shared.py`:

```py
import pytest

from remote_fixtures import remote

@pytest.fixture
def engine():
    return "sqlite://"

@pytest.fixture
def session(engine):
    reveal_type(engine)  # revealed: str
    return (engine, 1)

@pytest.fixture
def rows():
    yield [1, 2]
```

`conftest.py`:

```py
pytest_plugins = ["fixtures.shared"]
```

`tests/test_shared.py`:

```py
def test_it(engine, session, rows, remote) -> None:
    reveal_type(engine)  # revealed: str
    reveal_type(session)  # revealed: tuple[str, int]
    reveal_type(rows)  # revealed: list[int]
    reveal_type(remote)  # revealed: remote@test_it
```

### A plugin's fixture asking for its own name is given the one registered before it

pytest registers the plugins a module's `pytest_plugins` names in the order it names them, and a
fixture asking for its own name is given the fixture of that name behind it, here the one the plugin
registered before its own provides, and nothing else:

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

`fixtures/__init__.py`:

```py
```

`fixtures/first.py`:

```py
import pytest

@pytest.fixture
def db() -> int:
    return 1
```

`fixtures/second.py`:

```py
import pytest

@pytest.fixture
def db(db: int) -> str:  # ok
    return str(db)
```

`conftest.py`:

```py
pytest_plugins = ["fixtures.first", "fixtures.second"]
```

`tests/test_db.py`:

```py
def test_it(db) -> None:
    reveal_type(db)  # revealed: str
```

### A fixture two entry points declare is not known

pytest loads the entry points in the order `importlib.metadata` finds the installed distributions,
which is the order the filesystem lists them in, and nothing records. When two plugins provide a
fixture of the same name, the one registered last wins, and which that is is not known, so the
parameter is left unannotated, and the annotated one is not checked. A fixture only one of them
provides is known:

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

@pytest.fixture
def gadget() -> bytes:
    return b""
```

`/.venv/<path-to-site-packages>/pytest_second-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
second = pytest_second
```

`test_resource.py`:

```py
def test_it(resource, gadget) -> None:
    reveal_type(resource)  # revealed: resource@test_it
    reveal_type(gadget)  # revealed: bytes

# error: [unverifiable-fixture-type] "where which plugin's fixture `resource` pytest uses is not known"
def test_annotated(resource: bytes) -> None: ...
```

Of two entry points of one name, pluggy loads the one it finds first and skips the other, as a
plugin is registered under the name by then. Neither is certainly registered, so a fixture only one
of them provides is not known either: where the other loads, the name may be another plugin's
fixture, or no fixture at all:

`/.venv/<path-to-site-packages>/pytest_third/__init__.py`:

```py
import pytest

@pytest.fixture
def tool() -> int:
    return 1
```

`/.venv/<path-to-site-packages>/pytest_third-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
shared = pytest_third
```

`/.venv/<path-to-site-packages>/pytest_fourth/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/pytest_fourth-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
shared = pytest_fourth
```

`test_tool.py`:

```py
def test_it(tool) -> None:
    reveal_type(tool)  # revealed: tool@test_it
```

### A plugin that cannot be read leaves unknown names unreported

An entry point whose object the checker cannot read, such as an attribute of a class, may provide
any fixture, so a name no readable plugin provides is neither reported nor typed.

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

`/.venv/<path-to-site-packages>/pytest_nested-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
nested = pytest_widgets:Widget.plugin
```

`test_widgets.py`:

```py
from pytest_widgets import Widget

# error: [unverifiable-fixture-type] "where a plugin of the session may provide `widget`, and the `pytest11` entry point `nested` cannot be read"
def test_it(widget, anything) -> None:
    reveal_type(widget)  # revealed: Widget
    reveal_type(anything)  # revealed: anything@test_it
```

### A plugin whose module does not resolve provides no fixture

pytest fails to load a plugin whose module it cannot import, so a plugin whose module does not
resolve provides no fixture, whether one of pytest's own core plugins, an entry point, a `-p` in
`addopts` or a `pytest_plugins` names it. One that is installed only as a compiled module, which the
checker cannot read without a stub, is the same, and its fixtures are reported:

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
default_plugins = ("absent",)
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/pytest_compiled-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
compiled = pytest_compiled
```

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
addopts = "-p missing_option_plugin"
```

`conftest.py`:

```py
pytest_plugins = ["missing_conftest_plugin"]
```

`test_plugins.py`:

```py
def test_it(anything) -> None:  # error: [unknown-fixture] "No fixture named `anything` is defined"
    ...
```

A `pytest_plugins` an import that does not resolve binds names no plugin:

`imported/conftest.py`:

```py
from missing import pytest_plugins  # error: [import-not-found]
```

`imported/test_imported.py`:

```py
def test_it(anything) -> None:  # error: [unknown-fixture] "No fixture named `anything` is defined"
    ...
```

### An import that does not resolve binds no fixture

A name an import binds from a module that does not resolve is no fixture, and neither is one a
module that resolves provides nothing of: pytest fails to import the test module or `conftest.py`
that imports it. A star import from a module that does not resolve binds no name at all:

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

`helpers/__init__.py`:

```py
```

`test_imports.py`:

```py
import missing  # error: [import-not-found]
from missing import imported  # error: [import-not-found]
from missing.submodule import nested  # error: [import-not-found]
from helpers import absent  # error: [missing-module-member]

# error: [unknown-fixture] "No fixture named `imported` is defined"
# error: [unknown-fixture] "No fixture named `nested` is defined"
# error: [unknown-fixture] "No fixture named `absent` is defined"
def test_it(missing, imported, nested, absent) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

`star/test_star.py`:

```py
from missing import *  # error: [import-not-found]

def test_it(anything) -> None:  # error: [unknown-fixture] "No fixture named `anything` is defined"
    ...
```

`star_conftest/conftest.py`:

```py
from missing import *  # error: [import-not-found]
```

`star_conftest/test_star_conftest.py`:

```py
def test_it(anything) -> None:  # error: [unknown-fixture] "No fixture named `anything` is defined"
    ...
```

A test class's body is read the same way:

`test_class.py`:

```py
class TestImports:
    from missing import imported  # error: [import-not-found]

    def test_it(self, imported) -> None:  # error: [unknown-fixture] "No fixture named `imported` is defined"
        ...
```

A statement that reads such a name first, as an assignment of an attribute of it, or of what calling
it gives back, or a decorator made from it, fails before it binds anything, so it binds no fixture
either. A fallback that runs when the import fails is read as any other binding:

`derived/conftest.py`:

```py
import missing  # error: [import-not-found]
from missing import Factory, make_fixture  # error: [import-not-found]

try:
    from missing import Random  # error: [import-not-found]

    random = Random.instance
except ImportError:
    random = None

made = make_fixture()
attribute = Factory.instance
annotated: object = missing.value

@missing.fixture  # error: [dynamic-function-decorator-return]
def decorated(): ...
```

`derived/test_derived.py`:

```py
def test_it(anything) -> None:  # error: [unknown-fixture] "No fixture named `anything` is defined"
    ...
```

`fallback/conftest.py`:

```py
import json

try:
    from missing import loads  # error: [import-not-found]
except ImportError:
    loads = json.loads

random = loads("{}")
```

`fallback/test_fallback.py`:

```py
def test_it(anything) -> None:  # no diagnostic
    ...
```

A module that provides a name through a module `__getattr__` provides what it gives back, which,
typed `Any`, may be a fixture of any name:

`lazy.py`:

```py
from typing import Any

def __getattr__(name: str) -> Any: ...
```

`lazy_typed.py`:

```py
def __getattr__(name: str) -> int:
    return 0
```

`test_lazy.py`:

```py
from lazy import provided

def test_it(provided, anything) -> None:  # no diagnostic
    ...
```

`test_lazy_typed.py`:

```py
from lazy_typed import provided

# error: [unknown-fixture] "No fixture named `provided` is defined"
def test_it(provided, anything) -> None:  # error: [unknown-fixture] "No fixture named `anything` is defined"
    ...
```

### A hook an import that does not resolve binds is not implemented

A `pytest_generate_tests` hook may parametrize any name, and a `pytest_ignore_collect` hook may
leave any test out, but one an import that does not resolve binds is neither:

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

`generated/conftest.py`:

```py
from missing import pytest_generate_tests  # error: [import-not-found]
```

`generated/test_generated.py`:

```py
def test_it(anything) -> None:  # error: [unknown-fixture] "No fixture named `anything` is defined"
    ...
```

`ignored/conftest.py`:

```py
from missing import pytest_ignore_collect  # error: [import-not-found]
```

`ignored/test_ignored.py`:

```py
def test_it(anything) -> None:  # error: [unknown-fixture] "No fixture named `anything` is defined"
    ...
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

`/.venv/<path-to-site-packages>/pytest_making.py`:

```py
import logging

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
def test_it(gadget) -> None: ...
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
import json

resource = json.loads("gadget")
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

### A value typed `Any` may hold a fixture of any name

A value the checker cannot see, such as what `json.loads` gives back, may be a fixture, and pytest
names a fixture by the `name` its decorator gives before the attribute that holds it. So a request
that nothing else in the scope provides is neither reported nor typed, while a fixture the scope is
found to provide keeps its type. A name imported from a module that does not resolve is none, as
pytest fails to import the plugin that imports it:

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

`/.venv/<path-to-site-packages>/pytest_unseen.py`:

```py
from missing import imported
```

`/.venv/<path-to-site-packages>/pytest_unseen-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
unseen = pytest_unseen
```

`test_plugin.py`:

```py
# error: [unknown-fixture] "No fixture named `imported` is defined"
def test_it(imported, anything) -> None:  # error: [unknown-fixture] "No fixture named `anything` is defined"
    ...
```

`local/conftest.py`:

```py
import json
import pytest

data = json.loads("{}")

@pytest.fixture
def known() -> int:
    return 1
```

`local/test_local.py`:

```py
from typing import reveal_type

def test_unseen(anything) -> None:  # no diagnostic
    ...
def test_known(known) -> None:
    reveal_type(known)  # revealed: int
```

### A declaration without a value binds nothing

A name annotated without a value binds no attribute of the module, so pytest finds nothing under it,
whatever it is declared as:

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

`declared/conftest.py`:

```py
from typing import Any

annotated: Any
```

`declared/test_declared.py`:

```py
# error: [unknown-fixture] "No fixture named `annotated` is defined"
def test_it(annotated, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

### A name bound by unpacking holds its own element

A tuple or list display gives each name of an unpacking one of its elements, so a name may hold a
fixture though a tuple is none:

```toml
[environment]
python = "/.venv"
python-version = "3.12"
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

`helpers.py`:

```py
import pytest

@pytest.fixture
def given() -> int:
    return 1
```

`unpacked/conftest.py`:

```py
import helpers

exposed, _count = helpers.given, 1
(first, [second]), *others, last = (0, [helpers.given]), 1, 2, helpers.given
```

`unpacked/test_unpacked.py`:

```py
def test_it(exposed, second, last) -> None:  # no diagnostic
    ...
```

and so may an alias of such a name:

`alias/conftest.py`:

```py
import helpers

_held, _count = helpers.given, 1
exposed = _held
```

`alias/test_alias.py`:

```py
def test_it(exposed) -> None:  # no diagnostic
    ...
```

Where no element may be a fixture, neither is the name bound to it, and a starred name is bound to a
list:

`plain/conftest.py`:

```py
first, second = 1, "two"
third, *others = 3, 4, 5
exposed = first
```

`plain/test_plain.py`:

```py
# error: [unknown-fixture] "No fixture named `first` is defined"
# error: [unknown-fixture] "No fixture named `others` is defined"
def test_it(first, others, exposed) -> None:  # error: [unknown-fixture] "No fixture named `exposed` is defined"
    ...
```

An element of a value that is not a display is read off its type. Where the checker reaches no type,
as after `if not TYPE_CHECKING:`, it may be a fixture of the name bound to it, so another name is
still reported:

`unreached/conftest.py`:

```py
import sys
from typing import TYPE_CHECKING

if not TYPE_CHECKING:
    major, minor = sys.version_info[:2]
```

`unreached/test_unreached.py`:

```py
def test_it(major, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

### An alias holds what its source holds, however the source is declared

`alias = source` binds the value `source` holds where it is read. A declaration of `source` does not
change that value: `_hidden` below holds `None`, whatever `Any` lets the checker take it for, so
`exposed` holds no fixture, and a name nothing provides is reported:

```toml
[environment]
python = "/.venv"
python-version = "3.12"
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

`hidden/conftest.py`:

```py
from typing import Any

_hidden: Any = None
exposed = _hidden
```

`hidden/test_hidden.py`:

```py
# error: [unknown-fixture] "No fixture named `exposed` is defined"
def test_it(exposed, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

What the source holds is read where the alias reads it, so a binding of the source after the alias
changes nothing, and an alias of a value that may be a fixture may hold one, under any name:

`rebound_after/conftest.py`:

```py
import json

_loaded = json.loads("{}")
exposed = _loaded
_loaded = None
```

`rebound_after/test_rebound_after.py`:

```py
def test_it(anything) -> None:  # no diagnostic
    ...
```

An alias that reads itself, as one in a loop does, holds only what its other sources hold:

`loop/conftest.py`:

```py
from typing import Any

value: Any = None
for _ in range(2):
    value = value
```

`loop/test_loop.py`:

```py
def test_it(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

while one in a loop reads what a later pass of the loop binds:

`helpers.py`:

```py
import pytest

@pytest.fixture
def given() -> int:
    return 1
```

`loop_later/conftest.py`:

```py
from typing import Any

import helpers

_hidden: Any = None
for _ in range(2):
    exposed = _hidden
    _hidden = helpers.given
_hidden = None
```

`loop_later/test_loop_later.py`:

```py
def test_it(anything) -> None:  # no diagnostic
    ...
```

A binding the checker does not reach may run where pytest runs, as one after `if not TYPE_CHECKING:`
or in the `else` of `if TYPE_CHECKING:` does. The alias's type leaves it out, so the alias may hold
a fixture whatever its type says, while a binding only a type checker runs binds nothing:

`not_type_checking/conftest.py`:

```py
from typing import TYPE_CHECKING, Any

import helpers

_hidden: Any = None
if not TYPE_CHECKING:
    _hidden = helpers.given
exposed = _hidden
_hidden = None
```

`not_type_checking/test_not_type_checking.py`:

```py
def test_it(exposed, anything) -> None:  # no diagnostic
    ...
```

`type_checking_else/conftest.py`:

```py
from typing import TYPE_CHECKING

import helpers

if TYPE_CHECKING:
    _hidden = None
else:
    _hidden = helpers.given
exposed = _hidden
```

A value read off a name or an attribute is taken for a fixture of the alias's own name, as it is
where no alias reads it, so another name is still reported:

`type_checking_else/test_type_checking_else.py`:

```py
def test_it(exposed, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

`type_checking_only/conftest.py`:

```py
from typing import TYPE_CHECKING, Any

import helpers

_hidden: Any = None
if TYPE_CHECKING:
    _hidden = helpers.given
exposed = _hidden
```

`type_checking_only/test_type_checking_only.py`:

```py
# error: [unknown-fixture] "No fixture named `exposed` is defined"
def test_it(exposed, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

So may one on a python version the checker does not check, here 3.12:

`version/conftest.py`:

```py
import sys
from typing import Any

import helpers

_hidden: Any = None
if sys.version_info >= (3, 13):
    _hidden = helpers.given
exposed = _hidden
_hidden = None
```

`version/test_version.py`:

```py
def test_it(exposed, anything) -> None:  # no diagnostic
    ...
```

A function that binds the source with `global` may do so where the checker does not reach too:

`global_write/conftest.py`:

```py
from typing import TYPE_CHECKING, Any

import helpers

_hidden: Any = None

def set_up() -> None:
    global _hidden
    if not TYPE_CHECKING:
        _hidden = helpers.given

set_up()
exposed = _hidden
```

`global_write/test_global_write.py`:

```py
def test_it(exposed) -> None:  # no diagnostic
    ...
```

and so may the module a name is imported from, whether an alias reads that name or not:

`slots.py`:

```py
from typing import TYPE_CHECKING, Any

import helpers

held: Any = None
if not TYPE_CHECKING:
    held = helpers.given
```

`imported/conftest.py`:

```py
from slots import held

exposed = held
```

`imported/test_imported.py`:

```py
def test_it(exposed, held) -> None:  # no diagnostic
    ...
```

A name that two modules only import from each other, where the checker does not reach, holds
nothing:

`one.py`:

```py
from typing import TYPE_CHECKING, Any

slot: Any = None
if not TYPE_CHECKING:
    from two import slot
```

`two.py`:

```py
from typing import TYPE_CHECKING, Any

slot: Any = None
if not TYPE_CHECKING:
    from one import slot
```

`import_cycle/conftest.py`:

```py
from one import slot

exposed = slot
```

`import_cycle/test_import_cycle.py`:

```py
def test_it(exposed) -> None:  # error: [unknown-fixture] "No fixture named `exposed` is defined"
    ...
```

A source that may be unbound, or deleted, in a class body is read from the module where the alias
reads it, which may hold anything the alias's type allows. Here that is a fixture, which pytest
reads off the class through `staticmethod`:

`unbound/test_unbound.py`:

```py
from typing import Any

import helpers

def flag() -> bool:
    return False

_hidden = staticmethod(helpers.given)

class TestUnbound:
    if flag():
        _hidden: Any = None
    exposed = _hidden

    def test_it(self, exposed, anything) -> None:  # no diagnostic
        ...

class TestDeleted:
    _hidden: Any = None
    if not flag():
        del _hidden
    exposed = _hidden

    def test_it(self, exposed, anything) -> None:  # no diagnostic
        ...

def test_outside(exposed) -> None:  # error: [unknown-fixture] "No fixture named `exposed` is defined"
    ...
```

An alias of a fixture, or of another alias of one, holds that fixture, which pytest finds under the
alias's name too:

`fixture/conftest.py`:

```py
import pytest

from helpers import given

@pytest.fixture
def made() -> str:
    return ""

exposed = given
again = exposed
also_made = made
```

`fixture/test_fixture.py`:

```py
from typing import reveal_type

def test_it(exposed, again, also_made) -> None:
    reveal_type(exposed)  # revealed: int
    reveal_type(again)  # revealed: int
    reveal_type(also_made)  # revealed: str

def test_missing(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

### An alias of a name that is bound again holds what the name held before

An alias takes the fixture its source holds where the alias reads it, so a fixture defined under the
source's name later is not what the alias gives:

```toml
[environment]
python = "/.venv"
python-version = "3.12"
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

`hidden/conftest.py`:

```py
from typing import Any

_hidden: Any = None
exposed = _hidden
```

`hidden/test_hidden.py`:

```py
# error: [unknown-fixture] "No fixture named `exposed` is defined"
def test_it(exposed, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

What the source holds is read where the alias reads it, so a binding of the source after the alias
changes nothing, and an alias of a value that may be a fixture may hold one, under any name:

`rebound_after/conftest.py`:

```py
import json

_loaded = json.loads("{}")
exposed = _loaded
_loaded = None
```

`rebound_after/test_rebound_after.py`:

```py
def test_it(anything) -> None:  # no diagnostic
    ...
```

An alias that reads itself, as one in a loop does, holds only what its other sources hold:

`loop/conftest.py`:

```py
from typing import Any

value: Any = None
for _ in range(2):
    value = value
```

`loop/test_loop.py`:

```py
def test_it(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

while one in a loop reads what a later pass of the loop binds:

`test_module.py`:

```py
from typing import reveal_type
import pytest

@pytest.fixture
def made() -> int:
    return 1

exposed = made
again = exposed

@pytest.fixture
def made() -> str:
    return ""

later = made

def test_it(exposed, again, later, made) -> None:
    reveal_type(exposed)  # revealed: int
    reveal_type(again)  # revealed: int
    reveal_type(later)  # revealed: str
    reveal_type(made)  # revealed: str
```

The same goes for a name an import binds again:

`first.py`:

```py
import pytest

@pytest.fixture
def held() -> int:
    return 1
```

`second.py`:

```py
import pytest

@pytest.fixture
def held() -> str:
    return ""
```

`test_imported.py`:

```py
from typing import reveal_type
from first import held

exposed = held
from second import held

def test_it(exposed, held) -> None:
    reveal_type(exposed)  # revealed: int
    reveal_type(held)  # revealed: str
```

A class body reads a name it has not bound yet from the module, as the module is where the class is
defined:

`test_class.py`:

```py
from typing import reveal_type
import pytest

@pytest.fixture
def _made() -> int:
    return 1

class TestIt:
    exposed = staticmethod(_made)
    @pytest.fixture
    def _made(self) -> bytes:
        return b""
    own = _made

    def test_it(self, exposed, own) -> None:
        reveal_type(exposed)  # revealed: int
        reveal_type(own)  # revealed: bytes

@pytest.fixture
def _made() -> str:
    return ""

class TestLater:
    exposed = staticmethod(_made)

    def test_it(self, exposed) -> None:
        reveal_type(exposed)  # revealed: str
```

What the source is bound to later may be no fixture at all:

`test_gone.py`:

```py
from typing import reveal_type
import pytest

@pytest.fixture
def _made() -> int:
    return 1

exposed = _made
_made = None  # error: [invalid-assignment]
missing = _made

def test_it(exposed) -> None:
    reveal_type(exposed)  # revealed: int

# error: [unknown-fixture] "No fixture named `missing` is defined"
def test_missing(missing) -> None: ...
```

An alias in a loop may hold what an earlier iteration bound:

`test_loop.py`:

```py
from typing import reveal_type
import pytest

@pytest.fixture
def _first() -> int:
    return 1

@pytest.fixture
def _second() -> str:
    return ""

_held = _first
for _ in range(2):
    exposed = _held
    _held = _second

def test_it(exposed) -> None:
    reveal_type(exposed)  # revealed: int | str
```

A name written through `globals()` is an alias too:

`test_written.py`:

```py
from typing import reveal_type
import pytest

@pytest.fixture
def _made() -> int:
    return 1

globals()["exposed"] = _made

@pytest.fixture
def _made() -> str:
    return ""

def test_it(exposed) -> None:
    reveal_type(exposed)  # revealed: int
```

An alias of a name that something else may have rebound before the read is as unknown as the name:

`test_rebound.py`:

```py
from typing import TYPE_CHECKING

import pytest

@pytest.fixture
def _number() -> int:
    return 1

@pytest.fixture
def _text() -> str:
    return ""

written = None
globals()["written"] = _number
exposed_written = written

@pytest.fixture
def written() -> int:
    return 1

swapped = _number

def swap() -> None:
    global swapped
    swapped = _text

swap()
exposed_swapped = swapped

@pytest.fixture
def swapped() -> int:
    return 1

checked = _number
if TYPE_CHECKING:
    checked = _number
exposed_checked = checked
checked = _number

def test_it(
    exposed_written: int,  # error: [unverifiable-fixture-type]
    exposed_swapped: str,  # error: [unverifiable-fixture-type]
    exposed_checked: int,  # error: [unverifiable-fixture-type]
) -> None: ...
```

A class gives back what one `staticmethod` holds, so one inside another holds no fixture, and the
name is looked up further out:

`static/conftest.py`:

```py
import pytest

@pytest.fixture
def exposed() -> str:
    return ""
```

`static/test_static.py`:

```py
from typing import reveal_type

import pytest

@pytest.fixture
def made() -> int:
    return 1

class TestStatic:
    made = staticmethod(made)
    exposed = staticmethod(made)
    again = made

    def test_it(self, made, exposed, again) -> None:
        reveal_type(made)  # revealed: int
        reveal_type(exposed)  # revealed: str
        reveal_type(again)  # revealed: int
```

A fixture held only by its alias overrides nothing. When it asks for its own name, it is given the
fixture of that name a test would be:

`kept/conftest.py`:

```py
import pytest

@pytest.fixture
def client() -> int:
    return 1
```

`kept/test_deleted.py`:

```py
import pytest

@pytest.fixture
def client(client: int) -> str:  # no diagnostic
    return str(client)

wrapped = client
del client

def test_it(wrapped: str, client: int) -> None: ...
```

`kept/test_overridden.py`:

```py
from typing import reveal_type

import pytest

@pytest.fixture
def client(client: int) -> str:  # no diagnostic
    return str(client)

plain = client

@pytest.fixture
def client(plain: str) -> bytes:
    return plain.encode()

def test_it(client) -> None:
    reveal_type(client)  # revealed: bytes
```

### In basedpython an alias of a declared type may hold a converted value

A basedpython assignment to a declared type converts the value it assigns where the two types call
for it, so the target holds what `__into__` gives back rather than its source's value, and the alias
rule does not apply:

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

`helpers.py`:

```py
import pytest

@pytest.fixture
def given() -> int:
    return 1
```

`conftest.by`:

```by
from _pytest.fixtures import FixtureFunctionDefinition

import helpers

class Source:
    def __into__(self) -> FixtureFunctionDefinition:
        return helpers.given

hidden: Source = Source()
exposed: FixtureFunctionDefinition = hidden
```

`test_converted.py`:

```py
def test_it(exposed, anything) -> None:  # no diagnostic
    ...
```

### A plugin's names declared `Any` and assigned from an import that may fail

A plugin may declare names `Any` and assign them what an import gives, or `None` where that import
fails, as pytest-rerunfailures does with names pytest 9 added. Each of them holds a class, an object
that is no fixture, or `None`, so the plugin hides no missing fixture:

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

`/.venv/<path-to-site-packages>/_pytest/subtests.py`:

```py
class SubtestReport: ...
class StashKey: ...

failed_subtests_key = StashKey()
```

`/.venv/<path-to-site-packages>/pytest_rerun.py`:

```py
from typing import Any

failed_subtests_key: Any
SubtestReport: Any
_failed_subtests_key: Any = None
_SubtestReport: Any = None

try:
    from _pytest.subtests import SubtestReport as _SubtestReport
    from _pytest.subtests import failed_subtests_key as _failed_subtests_key
except ImportError:
    pass

failed_subtests_key = _failed_subtests_key
SubtestReport = _SubtestReport
```

`/.venv/<path-to-site-packages>/pytest_rerun-1.0.dist-info/entry_points.txt`:

```text
[pytest11]
rerun = pytest_rerun
```

`test_rerun.py`:

```py
def test_it(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

### pytest's own backports hold no fixture

Below python 3.11, pytest's own modules and anyio's plugin import `ExceptionGroup` from the
`exceptiongroup` backport, and pytest-asyncio's plugin imports `Runner` from
`backports.asyncio.runner`. An environment of a later python does not install either, so where the
configured python version is older these imports do not resolve. Like any import that does not
resolve, they hold no fixture, so they hide no missing one:

```toml
[environment]
python = "/.venv"
python-version = "3.10"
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
default_plugins = ("runner",)
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (9, 0, 0)
```

`/.venv/<path-to-site-packages>/_pytest/runner.py`:

```py
import sys

if sys.version_info < (3, 11):
    from exceptiongroup import BaseExceptionGroup
```

`/.venv/<path-to-site-packages>/pytest_asyncio/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/pytest_asyncio/plugin.py`:

```py
import sys

if sys.version_info >= (3, 11):
    from asyncio import Runner
else:
    from backports.asyncio.runner import Runner
```

`/.venv/<path-to-site-packages>/pytest_asyncio-1.5.0.dist-info/entry_points.txt`:

```text
[pytest11]
asyncio = pytest_asyncio.plugin
```

`/.venv/<path-to-site-packages>/anyio/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/anyio/pytest_plugin.py`:

```py
import sys

if sys.version_info < (3, 11):
    from exceptiongroup import ExceptionGroup
```

`/.venv/<path-to-site-packages>/anyio-4.0.dist-info/entry_points.txt`:

```text
[pytest11]
anyio = anyio.pytest_plugin
```

`test_backports.py`:

```py
def test_it(missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    ...
```

### What a binding holds is read by its type, in a module and in a class

Whatever is called, its type says what a call gives back, so `getattr`, `typing.cast` or `copy.copy`
may give back a fixture, under any name, and a mock does not:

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

`helper.py`:

```py
import pytest

@pytest.fixture
def fx() -> int:
    return 1
```

`passed/test_passed.py`:

```py
import copy
from typing import Any, cast
import helper

other = getattr(helper, "fx")
third = cast(Any, helper.fx)
fourth = copy.copy(helper.fx)

def test_it(other, third, fourth, anything) -> None:  # no diagnostic
    ...
```

`mocked/test_mocked.py`:

```py
from unittest import mock

class TestMocked:
    replaced = mock.MagicMock()

    def test_it(self, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        ...
```

A fixture held again under another name, by an assignment, a `staticmethod` in a class or a write to
the module's namespace, is found under that name, and no other name is left unreported. A write is
read as the binding of its name only where it certainly runs and nothing else may bind the name;
otherwise what the name holds is not known:

`aliased/conftest.py`:

```py
import sys
import pytest

@pytest.fixture
def base() -> int:
    return 1

again = base
globals()["written"] = base

if sys.platform == "win32":
    globals()["conditional"] = base

globals()["rebound"] = base
rebound = None
```

`aliased/test_aliased.py`:

```py
from typing import reveal_type
import pytest

@pytest.fixture
def _impl() -> str:
    return ""

class TestHeld:
    held = staticmethod(_impl)

    def test_held(self, held) -> None:
        reveal_type(held)  # revealed: str

    def test_missing(self, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
        ...

def test_again(again, written, conditional) -> None:
    reveal_type(again)  # revealed: int
    reveal_type(written)  # revealed: int
    reveal_type(conditional)  # revealed: conditional@test_again

def test_other(other) -> None:  # error: [unknown-fixture] "No fixture named `other` is defined"
    ...
def test_rebound(rebound) -> None:
    reveal_type(rebound)  # revealed: rebound@test_rebound
```

A write through the namespace that may rebind any name, such as `globals().update(...)` or a write
under a name that is not a literal, may rebind a fixture the module or class declares, so what a
request of one is given is not known. One under an f-string name may rebind only the names it
matches:

`updated/test_updated.py`:

```py
from typing import reveal_type
import pytest

@pytest.fixture
def thing() -> int:
    return 1

globals().update(thing=pytest.fixture(name="thing")(lambda: "s"))

def test_updated(thing) -> None:
    reveal_type(thing)  # revealed: thing@test_updated
```

`keyed/test_keyed.py`:

```py
from typing import reveal_type
import pytest

@pytest.fixture
def thing() -> int:
    return 1

for key in ["thing"]:
    globals()[key] = pytest.fixture(name=key)(lambda: "s")

def test_keyed(thing) -> None:
    reveal_type(thing)  # revealed: thing@test_keyed
```

`patterned/test_patterned.py`:

```py
from typing import reveal_type
import pytest

@pytest.fixture
def thing() -> int:
    return 1

globals()[f"other_{1}"] = pytest.fixture(lambda: "s")

def test_patterned(thing) -> None:
    reveal_type(thing)  # revealed: int
```

`classed/test_classed.py`:

```py
from typing import reveal_type
import pytest

class TestWritten:
    @pytest.fixture
    def thing(self) -> int:
        return 1

    vars()["thing"] = pytest.fixture(name="thing")(lambda self: "s")

    def test_classed(self, thing) -> None:
        reveal_type(thing)  # revealed: thing@test_classed
```

A test function a decorator makes a fixture of, by its type, is one, and pytest does not collect it
as a test:

`made/helpers.py`:

```py
import pytest

def my_fixture(function):
    return pytest.fixture(function)
```

`made/test_made.py`:

```py
from helpers import my_fixture

@my_fixture
def test_data() -> int:
    return 1

def test_use(test_data) -> None:  # no diagnostic
    ...
```

### A binding of a fixture that requests it

A binding that holds a fixture object may be a fixture of its own name, even when the fixture it
holds requests it, which pytest refuses as a recursive dependency, reported at the request. Its type
depends on the fixture's, which depends on the fixture's body, where the request is looked up. The
test module comes first, so that it is checked first and asks for the binding from inside that body:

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
def requests_alias(alias):  # error: [cyclic-fixture-dependency]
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

### Before pytest 8.4 pytest's own modules hold exactly the fixtures they declare

pytest's builtin plugins bind values whose types say nothing of whether they carry a fixture marker,
such as the keys of its stash. pytest's own modules, as the `RECORD` of the pytest distribution
lists them, are taken to hold only the fixtures they declare, so a name no fixture provides is
reported:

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
default_plugins = ("stash",)
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (8, 3, 5)
```

`/.venv/<path-to-site-packages>/_pytest/stash.py`:

```py
from typing import Any

from _pytest.fixtures import fixture

class StashKey: ...

key = StashKey()
loaded: Any = None

@fixture
def stashed() -> int:
    return 1
```

`/.venv/<path-to-site-packages>/pytest-8.3.5.dist-info/RECORD`:

```text
_pytest/__init__.py,sha256=a,1
_pytest/_version.py,sha256=a,1
_pytest/config/__init__.py,sha256=a,1
_pytest/fixtures.pyi,sha256=a,1
_pytest/stash.py,sha256=a,1
pytest/__init__.pyi,sha256=a,1
```

`test_own.py`:

```py
def test_it(stashed, missing) -> None:  # error: [unknown-fixture] "No fixture named `missing` is defined"
    reveal_type(stashed)  # revealed: int

class TestMissing:
    def test_method(self, missing) -> None: ...  # error: [unknown-fixture] "No fixture named `missing` is defined"
```

A class fixture that requests its own name, with no fixture of that name further out, requests
itself:

`test_own_cycle.py`:

```py
import pytest

class TestChain:
    @pytest.fixture
    # error: [cyclic-fixture-dependency] "Fixture `value` requests itself, with no fixture of that name further out for it to override"
    def value(self, value) -> int:
        return value

    def test_value(self, value) -> None: ...
```

A fixture method declared under another name takes the place of the base's fixture in the class, so
a test of the class that asks for the base's name finds none:

`test_own_renamed.py`:

```py
import pytest

class Base:
    @pytest.fixture
    def db(self) -> int:
        return 1

class TestRenamed(Base):
    @pytest.fixture(name="other")
    def db(self) -> int:
        return 2

    def test_db(self, db) -> None: ...  # error: [unknown-fixture] "No fixture named `db` is defined"
```

### From pytest 8.4 pytest's own modules hold exactly the fixtures they declare

From 8.4 a binding's type rules out most values, but not one typed `Any`, which pytest's own modules
are taken to hold no fixture in either:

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
default_plugins = ("stash",)
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (8, 4, 0)
```

`/.venv/<path-to-site-packages>/_pytest/stash.py`:

```py
from typing import Any

def load() -> Any: ...

loaded = load()
```

`/.venv/<path-to-site-packages>/pytest-8.4.0.dist-info/RECORD`:

```text
_pytest/__init__.py,sha256=a,1
_pytest/_version.py,sha256=a,1
_pytest/config/__init__.py,sha256=a,1
_pytest/fixtures.pyi,sha256=a,1
_pytest/stash.py,sha256=a,1
pytest/__init__.pyi,sha256=a,1
```

`test_own.py`:

```py
import pytest

def test_it(missing) -> None: ...  # error: [unknown-fixture] "No fixture named `missing` is defined"

class TestChain:
    @pytest.fixture
    # error: [cyclic-fixture-dependency] "Fixture `value` requests itself, with no fixture of that name further out for it to override"
    def value(self, value) -> int:
        return value

    def test_value(self, value) -> None: ...

class Base:
    @pytest.fixture
    def db(self) -> int:
        return 1

class TestRenamed(Base):
    @pytest.fixture(name="other")
    def db(self) -> int:
        return 2

    def test_db(self, db) -> None: ...  # error: [unknown-fixture] "No fixture named `db` is defined"
```

### A `_pytest` no pytest distribution installs may hold any fixture

The modules above are taken to hold only what they declare because the pytest distribution installs
them. The same modules, with no `RECORD` to say where they came from, are read as any other plugin
is:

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
default_plugins = ("stash",)
builtin_plugins = {*default_plugins, "pytester"}
```

`/.venv/<path-to-site-packages>/_pytest/_version.py`:

```py
__version_tuple__ = version_tuple = (8, 3, 5)
```

`/.venv/<path-to-site-packages>/_pytest/stash.py`:

```py
class StashKey: ...

key = StashKey()
```

`test_own.py`:

```py
def test_it(missing) -> None: ...  # no diagnostic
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
import json

tmp_path = json.loads("{}")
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

An installed plugin's fixture takes the type its declaration gives it. One that declares none
resolves, and is left gradual: nothing is recovered from the body of an installed plugin's function.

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
iterator. A decorator below the fixture's is applied, as pytest applies it, and the fixture provides
what calling the result gives.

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
    reveal_type(decorated)  # revealed: _GeneratorContextManager[int, None, None, Unknown, Unknown, Unknown]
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
parametrize any of them. Either is a source of the value the checker does not read, so the annotated
parameter is reported as one whose value cannot be verified.

`test_marked.py`:

```py
import pytest
from missing import marks  # error: [import-not-found]

pytestmark = marks

# error: [unverifiable-fixture-type] "where a mark of the `pytestmark` of `test_marked.py` that is not read may pass `widget`"
def test_it(widget: str) -> None: ...
```

`test_generated.py`:

```py
def pytest_generate_tests(metafunc):
    metafunc.parametrize("widget", ["a"])

# error: [unverifiable-fixture-type] "where a `pytest_generate_tests` hook of `test_generated.py` may parametrize `widget`"
def test_it(widget: str) -> None: ...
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

`/.venv/<path-to-site-packages>/_pytest/config/__init__.py`:

```py
default_plugins = ()
builtin_plugins = {*default_plugins, "pytester"}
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
