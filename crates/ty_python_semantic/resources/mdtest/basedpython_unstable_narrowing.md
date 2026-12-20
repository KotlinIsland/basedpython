# Narrowing unstable places

A test narrows the place it reads for the code it guards, and an assignment narrows the place it
binds for the code after it. Either is sound only while the place still holds the value narrowed to.
A local variable keeps it, since nothing but the function's own code assigns it. An attribute or a
subscript reads whatever the object holds at the time, and any call between the narrowing and the
read may change it. `analysis.narrow-unstable` says which of these unstable places a test or an
assignment still narrows.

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

So does an assignment:

```py
def g(a: A) -> None:
    a.x = 1
    reset(a)
    reveal_type(a.x)  # revealed: Literal[1]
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

A free variable that the enclosing function doesn't bind again after defining the nested function,
nor in a loop, keeps the value the nested function first sees, so it narrows there:

```py
def outer(x: int | None) -> None:
    def inner() -> None:
        if x is not None:
            reveal_type(x)  # revealed: int
```

A binding before the nested function is defined has run its last by the time the nested function
runs, so the free variable still narrows, by that binding as by a test:

```py
def rebound_before(arg: int | None) -> None:
    if arg is None:
        arg = 0

    def inner() -> None:
        reveal_type(arg)  # revealed: int

    f = lambda: reveal_type(arg)  # revealed: int
```

One the enclosing function binds again after defining the nested function is unstable, because that
function may rebind it while the nested one runs: a generator or a coroutine resumes between the
nested function's test and its read, and any function can run on another thread.

```py
def rebound_after(x: int | None) -> None:
    def inner() -> None:
        if x is not None:
            reveal_type(x)  # revealed: int | None
    x = None
```

A generator that hands out the nested function and then rebinds the name is one way the nested
function sees the name change between its test and its read:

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

## An assignment narrows only stable places under `none`

```toml
[analysis]
narrow-unstable = "none"
```

An assignment to an attribute doesn't narrow it, since `reset` may set it back to `None`. A read
gets the type the class declares for the attribute:

```py
class A:
    x: int | None = None
    y: int | None = None

def reset(a: A) -> None:
    a.x = None

def attribute(a: A) -> None:
    a.x = 1
    reset(a)
    reveal_type(a.x)  # revealed: int | None
```

Nor does an assignment to a subscript:

```py
def subscript(xs: list[int | None]) -> None:
    xs[0] = 1
    reveal_type(xs[0])  # revealed: int | None
```

An assignment to a local narrows it, so copying the value into one is how it stays narrowed:

```py
def local(a: A) -> None:
    x = 1
    a.x = x
    reset(a)
    reveal_type(x)  # revealed: Literal[1]
```

Every kind of binding is an assignment here: an unpacking, a chained assignment, a `for` loop's
target and a `with` statement's target.

```py
def unpacked(a: A) -> None:
    a.x, a.y = 1, None
    reveal_type(a.x)  # revealed: int | None
    reveal_type(a.y)  # revealed: int | None

def chained(a: A) -> None:
    a.x = a.y = 1
    reveal_type(a.x)  # revealed: int | None
    reveal_type(a.y)  # revealed: int | None

def looped(a: A) -> None:
    for a.x in [1, 2]:
        reveal_type(a.x)  # revealed: int | None

class Opened:
    def __enter__(self) -> int:
        return 1

    def __exit__(self, *args: object) -> None: ...

def with_target(a: A) -> None:
    with Opened() as a.x:
        reveal_type(a.x)  # revealed: int | None
```

An augmented assignment reads the attribute as its class declares it, not as the assignment before
it left it, and the attribute isn't narrowed to what `__iadd__` returns either:

```py
class Base:
    def __iadd__(self, other: int) -> "Derived":
        return Derived()

class Derived(Base): ...

class Counter:
    total: Base = Base()

def augmented(c: Counter) -> None:
    c.total = Derived()
    c.total += 1
    reveal_type(c.total)  # revealed: Base
```

An assignment to an attribute of `self` doesn't narrow it within the method either:

```py
class Owner:
    x: int | None = None

    def method(self) -> None:
        self.x = 1
        reveal_type(self.x)  # revealed: int | None
```

An attribute the class doesn't declare reads what is inferred for it from every assignment to it:

```py
class Undeclared:
    def __init__(self) -> None:
        self.v = None

    def method(self) -> None:
        self.v = 1
        reveal_type(self.v)  # revealed: None | int
```

A place nested in another is unstable too:

```py
class Outer:
    inner: A = A()
    items: list[int | None] = []

def nested(o: Outer) -> None:
    o.inner.x = 1
    reveal_type(o.inner.x)  # revealed: int | None
    o.items[0] = 1
    reveal_type(o.items[0])  # revealed: int | None
```

After a test whose branch assigns the place, neither the test nor the assignment narrows it:

```py
def assigned_in_branch(a: A) -> None:
    if a.x is None:
        a.x = 1
    reveal_type(a.x)  # revealed: int | None
```

An eager nested scope, such as a comprehension, reads the attribute without the assignment too:

```py
def comprehension(a: A) -> None:
    a.x = 1
    [reveal_type(a.x) for _ in range(1)]  # revealed: int | None
```

## A method that resets an attribute it was assigned

```toml
[analysis]
narrow-unstable = "none"
```

A call to a method that sets the attribute back to `None` makes a test for `None` hold, though the
attribute was assigned something else before the call, so the test isn't reported as always false:

```by
class Events:
    runtime: int? = None

    def handle(self) -> None:
        self.runtime = None

def f() -> None:
    let events = Events()
    events.runtime = 1
    events.handle()
    assert events.runtime is None  # ok
```

## An assignment to an unstable name doesn't narrow it under `none`

```toml
[analysis]
narrow-unstable = "none"
```

A name that a call may rebind isn't narrowed by an assignment either. A read gets the type a read
from another scope gets, which can't follow the flow: the declared type, where there is one.

A module-level name is unstable, since any function may rebind it through `global`:

```py
value: int | None = None

def reset() -> None:
    global value
    value = None

def assign_global() -> None:
    global value
    value = 1
    reset()
    reveal_type(value)  # revealed: int | None
```

That holds at module level too:

```py
value = 1
reveal_type(value)  # revealed: int | None
```

An undeclared name reads every binding its scope makes of it, combined, as a function reading it
does:

```py
count = 1
count = "a"
reveal_type(count)  # revealed: Literal[1, "a"]

def read_count() -> None:
    reveal_type(count)  # revealed: Literal[1, "a"]
```

So a module-level name that starts as `None` stays possibly `None` after it is bound to a value:

```py
class Shape:
    area: int

def make() -> Shape:
    return Shape()

shape = None
shape = make()
reveal_type(shape)  # revealed: None | Shape
shape.area  # error: [missing-union-attribute]
```

Every way of binding a module-level name adds to what a read of it gives, wherever the read is. A
walrus:

```py
def produce() -> int | None:
    return None

if (produced := produce()) is not None:
    reveal_type(produced)  # revealed: int | None
```

A name bound again after `del`:

```py
deleted = 1
del deleted
deleted = "a"
reveal_type(deleted)  # revealed: Literal[1, "a"]
```

A `try` and its `finally`:

```py
attempt = 1
try:
    attempt = produce()
finally:
    attempt = "done"
reveal_type(attempt)  # revealed: int | None | Literal["done"]
```

A `match` capture:

```py
match produce():
    case int() as captured:
        reveal_type(captured)  # revealed: int | Literal["other"]
    case _:
        captured = "other"
```

An `except` clause's name:

```py
error = 1
try:
    produce()
except ValueError as error:
    reveal_type(error)  # revealed: Literal[1] | ValueError
```

An import:

```py
import os

module = 1
import os as module

reveal_type(module)  # revealed: Literal[1] | <module 'os'>
```

A `for` loop's target and its `else` clause:

```py
for index in range(3):
    reveal_type(index)  # revealed: LiteralRange[0, 3] | Literal["finished"]
else:
    index = "finished"
```

A class body that declares a name `global` binds the module's name, and doesn't narrow it either:

```py
declared: int | None = None

class Sets:
    global declared
    declared = 1
    reveal_type(declared)  # revealed: None | int
```

A local that a nested function rebinds through `nonlocal` is unstable too:

```py
def shared(x: int | None) -> None:
    def clear() -> None:
        nonlocal x
        x = None

    x = 1
    clear()
    reveal_type(x)  # revealed: int | None
```

A class body that declares a local `nonlocal` rebinds it the same way:

```py
def class_rebinds(x: int | None) -> None:
    x = 1

    class C:
        nonlocal x
        x = None

    reveal_type(x)  # revealed: int | None
```

## An assignment to a stable name narrows it under `none`

```toml
[environment]
python-version = "3.12"

[analysis]
narrow-unstable = "none"
```

A local that nothing else rebinds is narrowed by each assignment to it:

```py
def local() -> None:
    x = None
    x = 1
    reveal_type(x)  # revealed: Literal[1]
```

So is a loop variable, by its loop and by a test of it:

```py
def looped(xs: list[int | None]) -> None:
    for x in xs:
        if x is not None:
            reveal_type(x)  # revealed: int
```

A list, set or dict comprehension runs to the end where it is written, as a class body does. Only
what it runs itself can rebind the local meanwhile: a walrus in it binds the local as the function's
own code would, and a function that rebinds the local through `nonlocal` makes it unstable wherever
it is read. Otherwise, the read gets what the line before it does:

```py
def comprehension() -> None:
    x = None
    x = 1
    [reveal_type(x) for _ in range(1)]  # revealed: Literal[1]

def class_body() -> None:
    x = None
    x = 1

    class C:
        reveal_type(x)  # revealed: Literal[1]
```

The type parameters of a generic class run where the class is written too:

```py
def generic_class_body(x: int | None) -> None:
    if x is None:
        x = 0

    class Box[T]:
        reveal_type(x)  # revealed: int
```

A generator expression runs when it is iterated, which can be after the function has rebound the
local. It reads the local as a nested function does: narrowed by the bindings before it, unless the
function binds the local again after it:

```py
def generator_before() -> None:
    x = None
    x = 1
    list(reveal_type(x) for _ in range(1))  # revealed: Literal[1]

def generator_after() -> None:
    x = None
    x = 1
    values = (reveal_type(x) for _ in range(1))  # revealed: None | Literal[1]
    x = None
    list(values)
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

The same goes for an assignment:

```py
def g(a: A) -> None:
    global value
    value = 1
    reveal_type(value)  # revealed: Literal[1]
    a.x = 1
    reveal_type(a.x)  # revealed: int | None
```

A local that a nested function rebinds through `nonlocal` is no module-level name, so an assignment
to it doesn't narrow it:

```py
def shared(x: int | None) -> None:
    def clear() -> None:
        nonlocal x
        x = None

    x = 1
    clear()
    reveal_type(x)  # revealed: int | None
```

A free variable is stable or not as it is under `none`: one the enclosing function binds only before
defining the nested function narrows, and one it binds again after doesn't:

```py
def free_before(arg: int | None) -> None:
    if arg is None:
        arg = 0

    def inner() -> None:
        reveal_type(arg)  # revealed: int

def free_after(arg: int | None) -> None:
    def inner() -> None:
        if arg is not None:
            reveal_type(arg)  # revealed: int | None
    arg = None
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
