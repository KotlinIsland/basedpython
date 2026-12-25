# distributing a call over a union argument

```toml
[environment]
python-version = "3.13"
```

a generic callable can be used at every specialization of its signature, so a call with a union
argument is the union of the calls with each alternative

## a constructor

solving `Pair(a)` once would give `Pair[int | str, int | str]`, which also holds a pair of an `int`
and a `str`. `a` is never one of those

```py
class Pair[B, C]:
    def __init__(self, x: tuple[B, C]): ...
    def first(self) -> B:
        raise NotImplementedError

    def second(self) -> C:
        raise NotImplementedError

def m(a: tuple[int, int] | tuple[str, str]):
    reveal_type(Pair(a))  # revealed: Pair[int, int] | Pair[str, str]
    result: Pair[int, int] | Pair[str, str] = Pair(a)  # ok
```

`__new__` and `__init__` are solved for the same alternative

```py
from typing import Self

class Both[B, C]:
    def __new__(cls, x: tuple[B, C]) -> Self:
        raise NotImplementedError

    def __init__(self, x: tuple[B, C]): ...
    def get(self) -> tuple[B, C]:
        raise NotImplementedError

def n(a: tuple[int, int] | tuple[str, str]):
    reveal_type(Both(a))  # revealed: Both[int, int] | Both[str, str]
```

## a function

```py
from collections.abc import Sequence

def swap[A, B](x: tuple[A, B]) -> tuple[B, A]:
    return x[1], x[0]

def twice[T](x: T) -> tuple[T, T]:
    return x, x

def m(pair: tuple[int, str] | tuple[bytes, None], x: int | None):
    reveal_type(swap(pair))  # revealed: tuple[str, int] | tuple[None, bytes]
    reveal_type(twice(x))  # revealed: tuple[int, int] | tuple[None, None]
```

every combination of several union arguments is an alternative

```py
def pair[A, B](a: A, b: B) -> tuple[A, B]:
    return a, b

def n(a: int | str, b: bytes | None):
    # revealed: tuple[int, bytes] | tuple[int, None] | tuple[str, bytes] | tuple[str, None]
    reveal_type(pair(a, b))
```

## a result the single solution describes better

a new list can take an `int` or a `str`, and neither a `list[int]` nor a `list[str]` can. where the
result is invariant the whole argument is solved at once

```py
def wrap[T](x: T) -> list[T]:
    return [x]

def m(x: int | str):
    reveal_type(wrap(x))  # revealed: list[int | str]
```

unless that is not what the result is declared to be

```py
class Box[T]:
    value: T
    def __init__(self, x: T): ...

def n(x: int | str):
    reveal_type(Box(x))  # revealed: Box[int | str]
    box: Box[int] | Box[str] = Box(x)  # ok
```

## an argument with no single solution

no `T` makes a `list[int]` and a `list[str]` both a `list[T]`, or satisfies both constraints

```py
def first[T](x: list[T]) -> T:
    return x[0]

def copy[T](x: list[T]) -> list[T]:
    return x

def constrained[T: (int, str)](x: T) -> list[T]:
    return [x]

def m(x: list[int] | list[str], y: int | str):
    reveal_type(first(x))  # revealed: int | str
    reveal_type(copy(x))  # revealed: list[int] | list[str]
    reveal_type(constrained(y))  # revealed: list[int] | list[str]
```

every alternative has to be accepted

```py
def n(y: int | bytes):
    constrained(y)  # error: [invalid-argument-type]
```

## a result that can only be worked out for each alternative

a `type def` whose body fails for the union gives the call no result, so the call is solved for each
alternative instead.

```by
type def Encoded[X] -> object:
    if X <= int:
        return bytes
    if X <= str:
        return str
    raise ValueError("one of `int` and `str`")

def encode[T](value: T) -> Encoded[T]:
    raise NotImplementedError

def f(value: int | str, other: int | bytes):
    reveal_type(encode(value))  # revealed: bytes | str
    # error: [invalid-argument-type] "`Encoded` could not be evaluated: "
    reveal_type(encode(other))  # revealed: Unknown
```

## a call that narrows its argument

what the call says of `x` is said once, so a call that narrows is always solved once

```py
from typing import TypeIs

def is_a[T](x: object, kind: tuple[T]) -> TypeIs[T]:
    raise NotImplementedError

def m(x: int | str | bytes, kinds: tuple[int] | tuple[str]):
    if is_a(x, kinds):
        reveal_type(x)  # revealed: int | str
```

## a collection that is still being filled

`rows` ends up a `list[int | str]` whichever alternative `name` is, so the call is solved for all of
them at once, and `view[1]` has what is appended later

```py
from collections.abc import Sequence

def view[L, T](label: L, rows: Sequence[T]) -> tuple[L, Sequence[T]]:
    return label, rows

def m(name: str | None):
    rows = [1]
    seen = view(name, rows)
    rows.append("a")
    reveal_type(seen[1])  # revealed: Sequence[int | str]
```

## a loop

what a loop holds is solved as a whole until it settles

```py
def swap[A, B](x: tuple[A, B]) -> tuple[B, A]:
    return x[1], x[0]

def m(start: tuple[int, str] | tuple[None, bytes], n: int):
    pair = start
    for _ in range(n):
        pair = swap(pair)  # ok
    first, second = pair  # ok
```

a loop that wraps its value in the last one makes a type that never stops growing. the whole
argument is solved at once, and the loop settles as it does for any other value

```py
from collections.abc import Iterable, Sequence

def listed[T](x: Iterable[T]) -> list[T]:
    return list(x)

def sequence[T](x: Iterable[T]) -> Sequence[T]:
    return list(x)

def n(count: int):
    a = (0,)
    b = (0,)
    for _ in range(count):
        a = (listed(a),)  # ok
        b = (sequence(b),)  # ok
```

## a chain of calls

each call has every combination of what the one before it returned. past a limit the whole argument
is solved at once

```py
class Cell[T]:
    def __init__(self, x: T) -> None: ...
    def get(self) -> T:
        raise NotImplementedError

    def zip[U](self, other: "Cell[U]") -> "Cell[tuple[T, U]]":
        raise NotImplementedError

def m(x: int | str):
    a = Cell(x)
    # revealed: Cell[tuple[int, int]] | Cell[tuple[int, str]] | Cell[tuple[str, int]] | Cell[tuple[str, str]]
    reveal_type(a.zip(a))
    b = a.zip(a).zip(a.zip(a))
    c = b.zip(b)
    c.zip(c)  # ok
```

## an intersection of callables

no element accepts the whole argument, and one accepts each alternative

```py
from typing import Callable
from ty_extensions import Intersection

def m(f: Intersection[Callable[[int], bytes], Callable[[str], None]], x: int | str, y: int | bytes):
    reveal_type(f(1))  # revealed: bytes
    reveal_type(f(x))  # revealed: bytes | None
    # error: [invalid-argument-type]
    # error: [invalid-argument-type]
    f(y)
```

## naming the specializations

`&` between specializations of one class or function is a callable that takes what either takes, and
gives what the first one to take it gives

```by
class Pair[out A, out B]:
    init(x: tuple[A, B])

def f(a: tuple[int, int] | tuple[str, str], b: tuple[int, int], c: tuple[bytes, bytes]):
    reveal_type((Pair[int, int] & Pair[str, str])(a))  # revealed: final Pair[int, int] | final Pair[str, str]
    reveal_type((Pair[int, int] & Pair[str, str])(b))  # revealed: final Pair[int, int]
    # error: [invalid-argument-type]
    # error: [invalid-argument-type]
    (Pair[int, int] & Pair[str, str])(c)
```

an invariant class works the same way, though nothing is an instance of two of its specializations

```by
class Box[T]:
    init(var value: T)

def g(x: int | str):
    reveal_type((Box[int] & Box[str])(x))  # revealed: final Box[int] | final Box[str]
```

and so does a function

```by
def twice[T](x: T) -> tuple[T, T]:
    return x, x

def h(x: int | str):
    reveal_type((twice[int] & twice[str])(x))  # revealed: (int, int) | (str, str)
    (twice[int] & twice[str])(1 if x else "a")  # ok
```

a value typed by a constrained type parameter is one of its constraints, and a `reified` one says
which

```by
def constrained[reified T in (int, str)](x: list[T]):
    reveal_type((Box[list[int]] & Box[list[str]])(x))  # revealed: final Box[list[int]] | final Box[list[str]]
```

a specialization is called even where another is a subtype of it, as `Pair[bool, bool]` is of
`Pair[int, int]`

```by
def i(x: tuple[bool, bool], y: tuple[int, int]):
    reveal_type((Pair[bool, bool] & Pair[int, int])(x))  # revealed: final Pair[bool, bool]
    reveal_type((Pair[bool, bool] & Pair[int, int])(y))  # revealed: final Pair[int, int]
```

what stops a class from being constructed stops its specializations

```by
abstract class Shape[T]:
    init(var value: T)
    abstract def area() -> T: ...

class Hidden[T]:
    private init(var value: T)

def j(x: int | str):
    (Shape[int] & Shape[str])(x)  # error: [abstract-class-instantiation]
    (Hidden[int] & Hidden[str])(x)  # error: [private-constructor]
```

python has no value for the callee alone, so it can only be called

```by
Pair[int, int] & Pair[str, str]  # error: [unsupported-operator]
```

## a type argument the callee is given at runtime

the argument is tested to find out which alternative it is

```by
def show[T](t: T) -> tuple[T, T]:
    print(T)
    return t, t

def f(x: int | str):
    reveal_type(show(x))  # revealed: (int, int) | (str, str)
    (show[int] & show[str])(x)  # ok
    if x:
        (show[int] & show[str])(x)  # ok
```

where nothing tells, the whole argument is solved at once, as `print(T)` needs one answer

```by
def rows[T](t: T) -> tuple[T, T]:
    print(T)
    return t, t

def either() -> list[int] | list[str]:
    return [1]

reveal_type(rows(either()))  # revealed: (list[int] | list[str], list[int] | list[str])
```

a `list` does not record what it was made as, so nothing tells a `list[int]` from a `list[str]`, and
it is an error where no one solution covers both

```by
def first[T](data: list[T]) -> T:
    print(T)
    return data[0]

def made() -> list[int] | list[str]:
    return [1]

first(made())  # error: [unspecialized-reified-generic]
(first[int] & first[str])(made())  # error: [unspecialized-reified-generic]
```

a parameter's caller says which it was given

```by
def g(data: list[int] | list[str]):
    reveal_type(first(data))  # revealed: int | str
```

a method's caller does too, and python itself, which is what calls an `__init__`, does not

```by
class Reader:
    init(data: list[int] | list[str]):
        first(data)  # error: [unspecialized-reified-generic]

    static def read(data: list[int] | list[str]):
        first(data)

    def look(self, data: list[int] | list[str]):
        first(data)
```

what the caller says is the one type argument the alternatives differ in, so it says nothing of a
`T` solved to part of that

```by
def inner[K, V](data: tuple[K, list[V]]) -> tuple[K, V]:
    print(K, V)
    return data[0], data[1][0]

def h(data: tuple[str, list[int]] | tuple[str, list[bytes]]):
    inner(data)  # error: [unspecialized-reified-generic]
```

a class that can be tested for but not written here is named as such

```by
def nested(flag: bool):
    class Local: ...
    value = Local() if flag else 1
    (show[Local] & show[int])(value)  # error: [unspecialized-reified-generic] "Cannot decide which specialization to call"
```

## a method of an extension

an [extension](basedpython_extensions.md) method is given its type argument in the same way, whether
the argument is passed by position or by name

```by
extension str:
    def kind[T in (int, str)](self, x: T) -> object:
        return T

    static def fixed[T in (int, str)](x: T) -> object:
        return T

def kinds(x: int | str) -> list[object]:
    return ["a".kind(x), "a".kind(x=x), str.fixed(x)]

assert kinds(1) == [int, int, int]
assert kinds("b") == [str, str, str]
```

## a converted argument beside a union

an argument that is converted is converted the same way for each alternative of another

```by
class Meters:
    init(value: int)

    class def __from__(cls, value: int) -> Meters:
        return Meters(value)

def scaled[T](by: Meters, t: T) -> tuple[T, T]:
    return t, t

def f(x: int | str):
    reveal_type(scaled(3, x))  # revealed: (int, int) | (str, str)

def h(x: int | str, small: bool):
    by: 3 | 4 = 3 if small else 4
    reveal_type(scaled(by, x))  # revealed: (int, int) | (str, str)
```

an argument that does not fit is reported once, for the call

```by
def g(x: int | str):
    # error: [invalid-argument-type] "Expected `Meters`, found `"a"`"
    reveal_type(scaled("a", x))  # revealed: (int, int) | (str, str)
```

## a converted argument that several callables take

a class converts the argument for its second constructor method too, and each member of a union
takes it converted

```by
class Meters:
    init(value: int)

    class def __from__(cls, value: int) -> Meters:
        return Meters(value)

class Scaled[out T]:
    def __new__(cls, by: object, t: object) -> Self:
        return super().__new__(cls)

    def __init__(self, by: Meters, t: T):
        pass

def scaled[T](by: Meters, t: T) -> tuple[T, T]:
    return t, t

def shrunk[T](by: Meters, t: T) -> tuple[T, T]:
    return t, t

def f(x: int | str, small: bool):
    reveal_type(Scaled(3, x))  # revealed: final Scaled[int] | final Scaled[str]
    reveal_type((shrunk if small else scaled)(3, x))  # revealed: (int, int) | (str, str)
```

## a type argument the callee passes on or records

a function that only passes its type argument on needs one answer too, and so does a class, whose
instances record theirs

```by
def rows[T](t: T) -> tuple[T, T]:
    print(T)
    return t, t

def forward[T](t: T) -> tuple[T, T]:
    return rows(t)

class Cell[T]:
    init(value: T)
    def get(self) -> T:
        raise ValueError

def either() -> list[int] | list[str]:
    return [1]

reveal_type(forward(either()))  # revealed: (list[int] | list[str], list[int] | list[str])
reveal_type(Cell(either()))  # revealed: final Cell[list[int] | list[str]]
```
