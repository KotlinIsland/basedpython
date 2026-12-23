# basedpython-ui: recognising the framework

`basedpython_ui` is a compose-style ui framework. Its observables — `State[T]`, `StateList[T]`,
`StateDict[K, V]`, `Derived[T]` and `Ambient[T]`, declared in `basedpython_ui.runtime` — and its
`@composable` decorator are recognised by their resolved definitions, so the ui-specific checks can
build on them. The package re-exports everything from its `__init__`, and recognition follows the
re-export. Each section below installs a mock of the package in site-packages.

## the observables are ordinary generic classes

An observable's value keeps the type it was created with, whether the class is named directly or
through the constructor function.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/basedpython_ui/__init__.pyi`:

```pyi
from .runtime import (
    Ambient as Ambient,
    Derived as Derived,
    State as State,
    StateDict as StateDict,
    StateList as StateList,
    state as state,
)
```

`/.venv/<path-to-site-packages>/basedpython_ui/runtime.pyi`:

```pyi
from collections.abc import Iterator

class State[T]:
    value: T
    def __init__(self, initial: T) -> None: ...

class StateList[T]:
    def __iter__(self) -> Iterator[T]: ...

class StateDict[K, V]:
    def __getitem__(self, key: K) -> V: ...

class Derived[T]:
    value: T

class Ambient[T]:
    default: T

def state[T](initial: T) -> State[T]: ...
```

```by
from basedpython_ui import Ambient, Derived, State, StateDict, StateList, state

let count = state(0)
reveal_type(count)  # revealed: State[int]
reveal_type(count.value)  # revealed: int

let named = State("x")
reveal_type(named.value)  # revealed: str

def show(items: StateList[str], table: StateDict[str, int], total: Derived[float], theme: Ambient[str]):
    for item in items:
        reveal_type(item)  # revealed: str
    reveal_type(table["a"])  # revealed: int
    reveal_type(total.value)  # revealed: float
    reveal_type(theme.default)  # revealed: str
```

## a composable keeps its function type

Where `@composable` is identity-typed, as older releases of the framework declare it, a decorated
function is still the function it was written as — a trailing block, a `once` callback and every
other function-literal feature keep working through it. The decorator is recognised through the
package re-export and through its declaring module alike.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/basedpython_ui/__init__.pyi`:

```pyi
from .runtime import composable as composable
```

`/.venv/<path-to-site-packages>/basedpython_ui/runtime.pyi`:

```pyi
def composable[F](fn: F) -> F: ...
```

```by
from basedpython_ui import composable
from basedpython_ui.runtime import composable as declared

@composable
def Counter(label: str, once content: () -> None) -> None:
    content()

reveal_type(Counter)  # revealed: def Counter(label: str, once content: () -> None)

@composable
def App():
    Counter("clicks"):
        pass

@declared
def Row() -> None: ...

reveal_type(Row)  # revealed: def Row()

```

## a composable takes the site it is called from

`@composable` may add keyword parameters to the function it decorates. The function is still the one
it was written as, with those parameters in its signature, so a `context site: CallSite` is filled
at each call and a block still binds the composable's `once` parameter.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/basedpython_ui/__init__.byi`:

```byi
from .runtime export composable
from .app export compose_test
```

`/.venv/<path-to-site-packages>/basedpython_ui/runtime.byi`:

```byi
def composable[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P, context site: CallSite) -> R: ...
```

`/.venv/<path-to-site-packages>/basedpython_ui/app.byi`:

```byi
def compose_test(root: () -> None) -> None: ...
```

```by
from basedpython_ui import composable, compose_test

@composable
def Counter(label: str, start: int = 0, **options: int): ...

reveal_type(Counter)  # revealed: def Counter(label: str, start: int = 0, *, context site: CallSite, **options: int)

@composable
def Frame(once content: () -> None):
    content()

@composable
def Labelled[T](value: T):
    let copy: T = value

@composable
def App():
    let seen: str
    Counter("clicks")
    Counter("clicks", start=1, width=2)
    Labelled(1)
    Frame:
        seen = "set by the block"
    reveal_type(seen)  # revealed: "set by the block"

# error: [composable-outside-composition]
App()

compose_test:
    App()

# a call through a type that takes no site would have none to pass
# error: [invalid-assignment]
let root: () -> None = App
```

## an overloaded composable takes a site in every overload

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/basedpython_ui/runtime.byi`:

```byi
def composable[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P, context site: CallSite) -> R: ...
```

```by
from typing import overload
from basedpython_ui.runtime import composable

@overload
@composable
def Show(value: int): ...
@overload
@composable
def Show(value: str): ...
@composable
def Show(value: int | str): ...

@composable
def App():
    Show(1)
    Show("a")
```

## a parameter the decorator adds cannot be declared again

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/basedpython_ui/runtime.byi`:

```byi
def composable[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P, context site: CallSite) -> R: ...
```

```by
from basedpython_ui.runtime import composable

@composable
# error: [invalid-argument-type] "`Row` already takes `site`, which `@composable` adds"
def Row(site: str): ...
```
