# Narrowing unstable places

A test narrows the place it reads for the code it guards, which is sound only while the place still
holds the value the test saw. A local variable keeps it, since nothing but the function's own code
assigns it. An attribute or a subscript reads whatever the object holds at the time, and any call
between the test and the read may change it. `analysis.narrow-unstable` says which of these unstable
places a test still narrows.

## Every place narrows by default

```py
class A:
    x: int | None = None

def reset(a: A) -> None:
    a.x = None

def f(a: A) -> None:
    if a.x is not None:
        reset(a)
        reveal_type(a.x)  # revealed: int
```

## Only stable places narrow under `none`

```toml
[analysis]
narrow-unstable = "none"
```

An attribute no longer narrows, since `reset` may set it back to `None`:

```py
class A:
    x: int | None = None

def reset(a: A) -> None:
    a.x = None

def attribute(a: A) -> None:
    if a.x is not None:
        reset(a)
        reveal_type(a.x)  # revealed: int | None
```

Nor does a subscript:

```py
def subscript(xs: list[int | None]) -> None:
    if xs[0] is not None:
        reveal_type(xs[0])  # revealed: int | None
```

A local variable narrows, so copying the attribute into one is how its test narrows:

```py
def local(a: A) -> None:
    x = a.x
    if x is not None:
        reset(a)
        reveal_type(x)  # revealed: int
```

So does a copy made by a walrus in the test itself:

```py
def walrus(a: A) -> None:
    if (x := a.x) is not None:
        reset(a)
        reveal_type(x)  # revealed: int
```

A free variable that the enclosing function binds once, outside any loop, keeps the value the nested
function first sees, so it narrows there:

```py
def outer(x: int | None) -> None:
    def inner() -> None:
        if x is not None:
            reveal_type(x)  # revealed: int
```

One the enclosing function binds again is unstable, because that function may rebind it while the
nested one runs: a generator or a coroutine resumes between the nested function's test and its read,
and any function can run on another thread.

```py
from collections.abc import Callable, Iterator

def generator(x: int | None) -> Iterator[Callable[[], int]]:
    def inner() -> int:
        if x is not None:
            reveal_type(x)  # revealed: int | None
        return 0
    yield inner
    x = None
    yield inner
```

A binding in a loop runs once per pass, so it rebinds the name too, and so does a walrus in a
comprehension, which binds the name once per element:

```py
def looped(xs: list[int | None]) -> None:
    for x in xs:
        def inner() -> None:
            if x is not None:
                reveal_type(x)  # revealed: int | None

def comprehended(xs: list[int | None]) -> None:
    [y := x for x in xs]
    def inner() -> None:
        if y is not None:
            reveal_type(y)  # revealed: int | None
```

A local that a nested function rebinds through `nonlocal` is unstable, since a call may run that
function between the test and the read:

```py
def shared(x: int | None) -> None:
    def clear() -> None:
        nonlocal x
        x = None

    if x is not None:
        clear()
        reveal_type(x)  # revealed: int | None
```

A `nonlocal` declaration that only reads the name leaves it stable:

```py
def read_through_nonlocal(x: int | None) -> None:
    def read() -> int | None:
        nonlocal x
        return x

    if x is not None:
        read()
        reveal_type(x)  # revealed: int
```

A module-level name is unstable too, since any function may rebind it through `global`, including in
the function that declares it `global`:

```py
value: int | None = None

def module_name() -> None:
    if value is not None:
        reveal_type(value)  # revealed: int | None

def declared_global() -> None:
    global value
    if value is not None:
        reveal_type(value)  # revealed: int | None
```

A `match` on an attribute doesn't narrow it either:

```py
def matched(a: A) -> None:
    match a.x:
        case int():
            reveal_type(a.x)  # revealed: int | None
```

A `Final` name can't be rebound, so it narrows wherever it is declared:

```py
from typing import Final

def make() -> int | None:
    return 1

constant: Final = make()

def final_name() -> None:
    if constant is not None:
        reveal_type(constant)  # revealed: int
```

## An imported `Final` name is stable

```toml
[analysis]
narrow-unstable = "none"
```

A name imported from a module that declares it `Final` can't be rebound in the importing module
either:

`settings.py`:

```py
from typing import Final

def make() -> int | None:
    return 1

LIMIT: Final = make()
```

```py
from settings import LIMIT

def f() -> None:
    if LIMIT is not None:
        reveal_type(LIMIT)  # revealed: int
```

## An assertion guard on an attribute is unestablished under `none`

```toml
[analysis]
narrow-unstable = "none"
```

The body of a guard that asserts something of an attribute can't narrow the attribute either, so it
can't establish what it asserts, and a call to it narrows nothing:

```by
class A:
    x: int?

def check(a: A) -> asserts a.x is int:  # error: [unestablished-assertion-guard]
    if a.x is None:
        raise ValueError

def use(a: A) -> None:
    check(a)
    reveal_type(a.x)  # revealed: int | None
```

## Module-level names narrow under `module-names`

```toml
[analysis]
narrow-unstable = "module-names"
```

A module-level name is rebound much less often than an attribute, so this level narrows it and still
leaves attributes alone:

```py
class A:
    x: int | None = None

value: int | None = None

def f(a: A) -> None:
    if value is not None:
        reveal_type(value)  # revealed: int
    if a.x is not None:
        reveal_type(a.x)  # revealed: int | None
```

## A `let` name is stable

```toml
[analysis]
narrow-unstable = "none"
```

A `let` name can't be rebound, so it narrows at module level too:

```by
def make() -> int?:
    return 1

let value = make()

def f() -> int:
    if value is not None:
        return value + 1
    return 0
```
