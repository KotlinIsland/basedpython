# Refutable unpacking

An unpacking assignment binds all of its targets or none of them: if the value does not yield the
number of elements the targets ask for, it raises `ValueError` and nothing is bound. `basedpython`
reports an unpacking whose value is not known to have that number of elements.

## A variable-length tuple

`tuple[int, ...]` says nothing about how many elements there are, so two targets may be one too
many:

```py
def f() -> tuple[int, ...]:
    return ()

# error: [refutable-unpacking] "`tuple[int, ...]` may not have exactly 2 elements, which would raise `ValueError` when unpacked"
a, b = f()
```

## A variable-length tuple in a `.by` file

The check is not tied to a source language — a `.by` file reports the same unpacking:

```by
def f() -> tuple[int, ...]:
    return ()

a, b = f()  # error: [refutable-unpacking] "`(*: int)` may not have exactly 2 elements, which would raise `ValueError` when unpacked"
```

## A fixed-length tuple

A tuple whose length is part of its type is checked exactly, by the existing length diagnostics, and
is not reported here:

```py
def f() -> tuple[int, str]:
    return (1, "a")

a, b = f()
reveal_type(a)  # revealed: int
reveal_type(b)  # revealed: str
```

## Any iterable whose length is not in its type

A `list`, a `set` and a custom iterator are all as unknown in length as a variable-length tuple:

```py
class Iterator:
    def __next__(self) -> int:
        return 1

class Iterable:
    def __iter__(self) -> Iterator:
        return Iterator()

def f(numbers: list[int], names: set[str], values: Iterable):
    a, b = numbers  # error: [refutable-unpacking]
    c, d = names  # error: [refutable-unpacking]
    e, g = values  # error: [refutable-unpacking]
```

## A starred target

A starred target absorbs any number of elements, so it only requires the targets around it. Those
still have to be there: an empty list has nothing to give to `first`.

```py
def f(numbers: list[int]):
    # error: [refutable-unpacking] "`list[int]` may not have at least 1 element, which would raise `ValueError` when unpacked"
    first, *rest = numbers
    *rest2, last = numbers  # error: [refutable-unpacking]
```

Requiring nothing is always satisfied:

```py
def f(numbers: list[int]):
    (*everything,) = numbers
    reveal_type(everything)  # revealed: list[int]
```

## A narrowed length

Narrowing a variable-length tuple to a fixed length makes the unpacking safe:

```py
def f(values: tuple[int, ...]):
    if len(values) == 2:
        a, b = values
        reveal_type(a)  # revealed: int
        reveal_type(b)  # revealed: int
```

## A truthy tuple

The only falsy tuple is the empty one, so a tuple that tested truthy has at least one element. That
is enough for one target next to a starred one, whether the test is the tuple itself, its `len()`, a
walrus, or the `else` of a falsy test:

```py
def f(parts: tuple[str, ...], other: tuple[str, ...], flag: bool):
    if parts:
        *parent, leaf = parts
        reveal_type(leaf)  # revealed: str
        reveal_type((*parts,))  # revealed: tuple[str, *tuple[str, ...]]

    if len(parts):
        *parent, leaf = parts

    if not other:
        pass
    elif flag:
        *parent, leaf = other
    else:
        first, *rest = other

    if found := parts:
        *parent, leaf = found

def g(parts: tuple[str, ...]):
    if not parts:
        return
    *parent, leaf = parts  # ok
```

A splatted argument gets the same guarantee:

```py
def takes_one_then_any(a: str, *args: str): ...
def f(parts: tuple[str, ...]):
    if parts:
        takes_one_then_any(*parts)  # ok
```

A comparison of the length with a number is not a truthiness test, and narrows nothing here:

```py
def f(parts: tuple[str, ...]):
    if len(parts) > 0:
        *parent, leaf = parts  # error: [refutable-unpacking]
```

Truthiness only rules out the empty tuple, so anything more than one element is still a guess:

```py
def f(parts: tuple[str, ...]):
    if parts:
        # error: [refutable-unpacking] "`tuple[str, ...] & ~AlwaysFalsy` may not have exactly 1 element, which would raise `ValueError` when unpacked"
        (only,) = parts
        # error: [refutable-unpacking] "`tuple[str, ...] & ~AlwaysFalsy` may not have at least 2 elements, which would raise `ValueError` when unpacked"
        *parent, a, b = parts
```

## A falsy tuple

A tuple that tested falsy is empty, so an unpacking that needs an element from it is certain to
fail, and is reported as such:

```py
def f(parts: tuple[str, ...]):
    if not parts:
        () = parts  # ok
        *parent, leaf = parts  # error: [invalid-assignment] "Not enough values to unpack: Expected at least 1"
```

## A truthy tuple subclass

A subclass of `tuple` is truthy when it is non-empty too, unless it defines its own `__bool__`:

```py
class Path(tuple[str, ...]): ...

class AlwaysTrue(tuple[str, ...]):
    def __bool__(self) -> bool:
        return True

def f(path: Path, always: AlwaysTrue):
    if path:
        *parent, leaf = path  # ok

    if always:
        *parent, leaf = always  # error: [refutable-unpacking]
```

The same goes for a `__bool__` that comes from another class the value is known to be an instance
of, which the subclass of both inherits:

```py
class Truthy:
    def __bool__(self) -> bool:
        return True

def g(parts: tuple[str, ...]):
    if isinstance(parts, Truthy) and parts:
        *parent, leaf = parts  # error: [refutable-unpacking]
```

A `NewType` of a tuple is a tuple:

```py
from typing import NewType

Parts = NewType("Parts", tuple[str, ...])

def h(parts: Parts):
    if parts:
        *parent, leaf = parts  # ok
```

## A truthy type variable bounded by a tuple

A type variable bounded by a tuple is truthy exactly when its value is a non-empty tuple. A bound
that also admits a `list` is not:

```toml
[environment]
python-version = "3.12"
```

```py
def f[T: tuple[str, ...]](parts: T) -> T:
    if parts:
        *parent, leaf = parts  # ok
    return parts

def g[T: tuple[str, ...] | list[str]](parts: T) -> T:
    if parts:
        *parent, leaf = parts  # error: [refutable-unpacking]
    return parts
```

The same holds for a type variable declared with `TypeVar`, bounded or constrained:

```py
from typing import TypeVar

Bounded = TypeVar("Bounded", bound=tuple[str, ...])
Constrained = TypeVar("Constrained", tuple[int, ...], tuple[str, ...])

def h(parts: Bounded, other: Constrained) -> None:
    if parts:
        *parent, leaf = parts  # ok
    if other:
        *rest, last = other  # ok
```

## A truthy `TypeVarTuple`

How many elements a `tuple[*Ts]` has is what `Ts` stands for, so a truthiness test does not cut it
down, and `(*values,)` is still a `tuple[*Ts]`:

```toml
[environment]
python-version = "3.12"
```

```py
def f[*Ts](values: tuple[*Ts]) -> tuple[*Ts]:
    if values:
        *rest, last = values  # error: [refutable-unpacking]
        return (*values,)
    return values
```

## A truthy repeated tuple

A truthy `(int, str) * int` holds at least one whole `(int, str)`, and keeps the order of its
elements:

```by
def f(values: (int, str) * int):
    if values:
        first, second, *rest = values
        reveal_type(first)  # revealed: int
        reveal_type(second)  # revealed: str
        copy: (int, str) * int = (*values,)
```

## A truthy iterable that is not a tuple

A `list` or a `Sequence` is truthy when it is non-empty as well, but its type carries no length for
its truthiness to be read from, so testing it gives the unpacking nothing to go on:

```py
from typing import Sequence

def f(names: list[str], values: Sequence[str]):
    if names:
        # error: [refutable-unpacking] "`list[str] & ~AlwaysFalsy` may not have at least 1 element, which would raise `ValueError` when unpacked"
        *rest, last = names

    if values:
        *rest, last = values  # error: [refutable-unpacking]
```

## A mixed tuple

A mixed tuple pins its prefix and suffix and leaves the middle open, so it satisfies a starred
target that asks for no more than the two ends:

```toml
[environment]
python-version = "3.11"
```

```py
def f(values: tuple[int, *tuple[str, ...], bool]):
    first, *middle, last = values
    reveal_type(first)  # revealed: int
    reveal_type(last)  # revealed: bool

    # error: [refutable-unpacking] "`tuple[int, *tuple[str, ...], bool]` may not have exactly 3 elements, which would raise `ValueError` when unpacked"
    a, b, c = values
```

## A `for` loop and a `with` statement

Every binder that unpacks is checked, not just an assignment:

```py
class Manager:
    def __enter__(self) -> list[int]:
        return [1, 2]

    def __exit__(self, *args: object) -> None: ...

def f(rows: list[list[int]]):
    for a, b in rows:  # error: [refutable-unpacking]
        pass

    with Manager() as (c, d):  # error: [refutable-unpacking]
        pass

    [(e, g) for e, g in rows]  # error: [refutable-unpacking]
```

## A splatted argument

`f(*values)` binds the parameters positionally out of `values`, so a length that does not match is a
`TypeError` for the same reason `a, b = values` is a `ValueError`:

```py
def f(a: int, b: int): ...
def g(values: tuple[int, ...]):
    # error: [refutable-unpacking] "`tuple[int, ...]` may not have exactly 2 elements, which would raise `TypeError` when unpacked into this call"
    f(*values)
```

## A splatted argument after a written one

The arguments written before the splat count towards the parameters, and a parameter with a default
does not have to be reached:

```py
def f(a: int, b: int, c: int = 0): ...
def g(values: tuple[int, ...]):
    # error: [refutable-unpacking] "`tuple[int, ...]` may not have between 1 and 2 elements, which would raise `TypeError` when unpacked into this call"
    f(1, *values)
```

## A splatted argument that nothing constrains

An `*args` parameter takes however many elements are left, so a splat only has to reach the
parameters before it:

```py
def takes_any(*args: int): ...
def takes_one_then_any(a: int, *args: int): ...
def f(values: tuple[int, ...]):
    takes_any(*values)  # ok — nothing is required and nothing is too much
    # error: [refutable-unpacking] "`tuple[int, ...]` may not have at least 1 element, which would raise `TypeError` when unpacked into this call"
    takes_one_then_any(*values)
    takes_one_then_any(1, *values)  # ok — `a` is already filled
```

## A forwarded `ParamSpec`

The forwarding idiom stays quiet for the same reason: a `ParamSpec` pairs an `*args` argument with
an `*args` parameter.

```toml
[environment]
python-version = "3.12"
```

```py
from typing import Callable

def deco[**P, R](func: Callable[P, R]) -> Callable[P, R]:
    def wrapper(*args: P.args, **kwargs: P.kwargs) -> R:
        return func(*args, **kwargs)

    return wrapper
```

## A gradual value

A value with no type has opted out of checking, so there is nothing to report:

```py
from typing import Any

def f(value: Any):
    a, b = value
```

An `Any` *element* type is a different statement: the length of a `list[Any]` is just as unknown as
the length of a `list[int]`.

```py
from typing import Any

def f(values: list[Any]):
    a, b = values  # error: [refutable-unpacking]
```

## An `Unknown` element type

`Unknown` is what ty fills in where the code said nothing — an unannotated `*args` parameter, a bare
`tuple` annotation. A length is not worth complaining about when the contents were never stated
either:

```py
class Base:
    def __init__(self, a: int) -> None: ...

class Child(Base):
    def __init__(self, *args, **kwargs) -> None:
        super().__init__(*args, **kwargs)

def f(pair: tuple):  # error: [missing-type-argument]
    a, b = pair
```

## An unannotated parameter

An unannotated parameter is bounded by what its function's body asks of it, and unpacking it is one
of the things being asked. Reporting that would be complaining about a requirement read off the line
doing the complaining:

```py
def f(key):
    row, col = key
```

A type variable someone wrote is reported, because its bound is a claim about every value the
parameter can take:

```toml
[environment]
python-version = "3.12"
```

```py
def g[T: tuple[int, ...]](values: T):
    a, b = values  # error: [refutable-unpacking]
```

## A union

Each member of a union is checked on its own, so a union of a fixed-length and a variable-length
tuple is reported once:

```py
def f(values: tuple[int, int] | tuple[str, ...]):
    # error: [refutable-unpacking] "`tuple[str, ...]` may not have exactly 2 elements, which would raise `ValueError` when unpacked"
    a, b = values
```

## A value that is not iterable

A value that cannot be unpacked at all is reported as such, and not also as a refutable unpacking:

```py
def f(value: int):
    a, b = value  # error: [not-iterable]
```

## Turning the check off

The check is on by default. Setting `refutable-unpacking` to `ignore` in `[tool.ty.rules]` turns it
off for the whole project:

```toml
[rules]
refutable-unpacking = "ignore"
```

```py
def f(values: tuple[int, ...]):
    a, b = values
```

## Suppressing a single unpacking

With the check left on, one site can opt out:

```py
def f(values: tuple[int, ...]):
    a, b = values  # ty: ignore[refutable-unpacking]
```
