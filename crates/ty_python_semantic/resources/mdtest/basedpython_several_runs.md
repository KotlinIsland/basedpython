# several runs in one tuple

a tuple holds any number of runs, each where it is written. python's typing spec allows one at most

## joining two tuples keeps each where it is

```by
def f(numbers: (*: int), names: (*: str)):
    reveal_type((*numbers, *names))  # revealed: (*: int, *: str)
    reveal_type(numbers + names)  # revealed: (*: int, *: str)
    reveal_type((*numbers, True, *names))  # revealed: (*: int, True, *: str)
```

## writing one

```by
def f(row: (*: int, bool, *: str)):
    reveal_type(row)  # revealed: (*: int, bool, *: str)
    for element in row:
        reveal_type(element)  # revealed: int | str
```

## a tuple of known length

each element is taken by one of the runs, and the runs are taken in order

```by
a: (*: int, *: str) = (1, 2, "a")
b: (*: int, *: str) = (1, 2)
c: (*: int, *: str) = ("a",)
d: (*: int, *: str) = ()
e: (*: int, *: str) = ("a", 1)  # error: [invalid-assignment]
```

## one tuple of several runs as another

```by
from ty_extensions import static_assert
from ty_extensions._internal import is_assignable_to

static_assert(is_assignable_to((*: int, *: str), (*: int | str)))
static_assert(is_assignable_to((*: int), (*: int, *: str)))
static_assert(is_assignable_to((*: bool, *: str), (*: int, *: str)))
static_assert(not is_assignable_to((*: int | str), (*: int, *: str)))
static_assert(not is_assignable_to((*: str, *: int), (*: int, *: str)))
static_assert(not is_assignable_to((*: int, *: str), (*: int)))
```

## an element between two runs has to be there

```by
from ty_extensions import static_assert
from ty_extensions._internal import is_assignable_to

static_assert(is_assignable_to((*: int, bytes, *: str), (*: int | bytes, *: str)))
static_assert(is_assignable_to((int, bytes), (*: int, bytes, *: str)))
static_assert(not is_assignable_to((*: int, *: str), (*: int, bytes, *: str)))
```

## repeating one

a tuple of two runs written twice has four, so it is not the same tuple again

```by
def f(row: (*: int, *: str)):
    reveal_type(row * 2)  # revealed: (*: int | str)
```

## packs joined in a signature

the result holds the elements of both arguments, in order

```by
def concat[*A, *B](a: (*A), b: (*B)) -> (*A, *B):
    return (*a, *b)

reveal_type(concat((1, "a"), (b"",)))  # revealed: (1, "a", b"")

def f(numbers: (*: int), names: (*: str)):
    reveal_type(concat(numbers, names))  # revealed: (*: int, *: str)
```

## one tuple of two packs

nothing says where `A` ends and `B` starts

```by
def split[*A, *B](both: (*A, *B)) -> (list[(*A)], list[(*B)]):
    raise NotImplementedError

split((1, "a"))  # error: [invalid-argument-type]
```

## a pack given by another argument

`A` is known from `first`, so what follows it in `both` is checked

```by
def after[*A](first: (*A), both: (*A, *: str)) -> (*A):
    return first

reveal_type(after((1, 2), (1, 2, "a", "b")))  # revealed: (1, 2)
after((1, 2), (1, b"", "a"))  # error: [invalid-argument-type]
```

## a python file

by the typing spec's reading, joining two tuples of unknown length merges what they hold

```py
def f(numbers: tuple[int, ...], names: tuple[str, ...]):
    reveal_type((*numbers, *names))  # revealed: tuple[int | str, ...]
```

## a loop that adds runs

each time round adds more runs, so the tuple is widened to one run of every element

```by
def f(a: (*: int), b: (*: str), c: bool):
    x = a
    while c:
        x = x + b + a
    reveal_type(x)  # revealed: (*: int | str)
```

## the arguments of a variadic parameter of several runs

```by
def f(*args: *(*: int, *: str)) -> None: ...

f()
f(1, "a")
f("a", 1)  # error: [invalid-argument-type] "are not in the order of its runs"
f(1, "a", 2)  # error: [invalid-argument-type] "are not in the order of its runs"
f(b"")  # error: [invalid-argument-type] "Expected `int | str`, found `b""`"

def g[*A, *B](*args: *(*A, *B)) -> (*A, *B):
    return args

g(1, "a")  # error: [invalid-argument-type] "Nothing says which elements of `(*A, *B)` are `A`"
```

## an element between two packs

the element says where one pack ends and the other starts, if it fits in one place

```by
def f[*A, *B](both: (*A, bytes, *B)) -> ((*A), (*B)):
    raise NotImplementedError

reveal_type(f((1, b"", "a")))  # revealed: ((1,), ("a",))
f((b"", b"", "a"))  # error: [invalid-argument-type]
```

## an element between two runs counts towards the length

```by
def f(row: (*: int, bool, *: str)):
    first, *rest = row
    if len(row) == 0:
        reveal_type(row)  # revealed: Never

def g(row: (*: int, bool, *: str)) -> int:
    if row:  # error: [redundant-condition]
        return 1
```

## a class whose base has several runs

```by
class Row((*: int, *: str)): ...

Row((1, "a"))
Row(("a", 1))  # error: [invalid-argument-type]
```

## an element written before or after the run it belongs to

```by
def f(a: (int, *: int, *: str), b: (*: int, int, *: str)):
    x: (*: int, int, *: str) = a
    y: (int, *: int, *: str) = b
```

## where a run has no place

a run stands for any number of types, so only a type parameter that takes any number has a place for
it

```by
class A[*Ts]: ...
class B[T]: ...

a: A[*=int]  # ok
b: B[*=int]  # error: [invalid-type-form] "`*=` gives any number of type arguments, which only a type parameter like `*Ts` takes"
c: Union[*=int]  # error: [invalid-type-form] "`typing.Union` does not take any number of type arguments"
d: Optional[*=int]  # error: [invalid-type-form] "`typing.Optional` does not take any number of type arguments"
```

## a run comes before the named arguments

```by
class A[*Ts, **K]: ...

a: A[*=int, foo=str, **=bool]  # ok
b: A[foo=int, *=str]  # error: [invalid-syntax] "`*=` stands for positional arguments, so it must come before every named argument"
```

## a tuple of one run inside another tuple

the inner tuple is one element, in a `TypeAlias` as anywhere else a type is written

```by
from typing import TypeAlias

type Names = (*: str)
Legacy: TypeAlias = (int, (*Names))
type Alias = (int, (*Names))

def f(legacy: Legacy, alias: Alias):
    reveal_type(legacy)  # revealed: (int, (*: str))
    reveal_type(alias[1])  # revealed: (*: str)
```
