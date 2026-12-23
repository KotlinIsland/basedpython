# type holes

`_` in place of a type argument leaves the argument out. whatever completes the type gives it: the
value a declaration binds, or the call the type is used in

## a declaration

the value gives the argument, and the rest of the type is what the annotation says

```by
let numbers: list[_] = [1]
reveal_type(numbers)  # revealed: list[int]

let by_name: dict[str, _] = {"a": [1]}
reveal_type(by_name)  # revealed: dict[str, list[int]]

let nested: list[dict[_, int]] = [{"a": 1}]
reveal_type(nested)  # revealed: list[dict[str, int]]
```

## what the annotation does say is checked

```by
# error: [invalid-assignment]
let by_name: dict[str, _] = {1: 2}
```

## two holes are solved apart

```by
let pair: dict[_, _] = {"a": 1}
reveal_type(pair)  # revealed: dict[str, int]
```

## a variable is not held to the literal it starts with

```by
var pair: tuple[_, str] = (1, "a")
pair = (2, "b")  # ok
```

## a whole annotation

a declaration with no annotation already takes the type of its value

```by
# error: [invalid-type-form] "`_` leaves out a type argument, not a whole type"
let a: _ = 1
```

## a declaration with no value

nothing gives the argument, so the declaration is an error

```by
# error: [invalid-type-form] "Nothing here gives the type argument `_` leaves out"
var a: list[_]
```

## a parameter

the argument is different for every call, so there is nothing one `_` could stand for. `*` says a
parameter takes any argument

```by
# error: [invalid-type-form] "Nothing here gives the type argument `_` leaves out"
def f(xs: list[_]): ...

def g(xs: list[*]): ...  # ok
```

## a return type

```by
# error: [invalid-type-form] "Nothing here gives the type argument `_` leaves out"
def f() -> list[_]:
    return [1]
```

## a base class and an alias

```by
# error: [invalid-type-form] "Nothing here gives the type argument `_` leaves out"
class A(dict[str, _]): ...

# error: [invalid-type-form] "Nothing here gives the type argument `_` leaves out"
type B = list[_]
```

## a generic that is not called

```by
# error: [invalid-type-form] "Nothing here gives the type argument `_` leaves out"
a = list[_]
```

## in a tuple, a union or a callable type

```by
let pair: (_, str) = (1, "a")
reveal_type(pair)  # revealed: (1, "a")

xs: list[_]? = [1]
reveal_type(xs)  # revealed: list[int]
```

## a call

the arguments given are taken as they are, and the call gives the others as it does where none is
given

```by
def pair[A, B](a: A, b: B) -> (A, B):
    return (a, b)

reveal_type(pair(1, "a"))  # revealed: (1, "a")
reveal_type(pair[_, str](1, "a"))  # revealed: (1, str)
reveal_type(pair[int, _](1, "a"))  # revealed: (int, "a")

pair[_, str](1, 2)  # error: [invalid-argument-type]
```

## a constructor

```by
reveal_type(dict[str, _]({"a": 1}))  # revealed: final dict[str, int]
```

a class with only an `__init__` is constructed the same way

```by
class Box[T]:
    init(let value: T)

reveal_type(Box(1))  # revealed: final Box[1]
reveal_type(Box[_](1))  # revealed: final Box[1]
reveal_type(list[_]([1]))  # revealed: final list[int]
reveal_type(dict[str, _]({"a": 1}))  # revealed: final dict[str, int]
```

## an argument that is a union

a call that leaves out no argument is solved for each type of the union on its own. a `_` is one
type argument, so it is given one type that covers them all, whichever of them the call is reached
with

```by
class Pair[T, U]:
    init(let both: (T, U))

def f(x: (int, int) | (str, str)):
    reveal_type(Pair(x))  # revealed: final Pair[int, int] | final Pair[str, str]
    reveal_type(Pair[_, _](x))  # revealed: final Pair[int | str, int | str]
    reveal_type(Pair[_, object](x))  # revealed: final Pair[int | str, object]
```

## a bound still holds

the argument a call gives has to meet the bound of the type parameter it is given to

```by
def same[T: int](a: T) -> T:
    return a

same[_](1)  # ok
same[_]("a")  # error: [invalid-argument-type]
```

## a pack

`_` is one type argument, so given to a pack it is one element of it

```by
def together[*Ts](*args: *Ts) -> (*Ts):
    return args

reveal_type(together[_, str](1, "a"))  # revealed: (1, str)

together[_](1, "a")  # error: [too-many-positional-arguments]
```

## a parameter list

`_` is a type, which a parameter list is not

```by
class A[P: (...)]: ...

A[_]()  # error: [invalid-type-form] "`_` leaves out one type argument, not a parameter list"
```

## the value has to give one type argument

```by
def f(either: list[int] | list[str], top: list[*], unchecked: list[dynamic]):
    a: list[_] = either  # error: [invalid-assignment] "No one type argument for `_` makes `list[_]` accept `list[int] | list[str]`"
    b: list[_] = top  # error: [invalid-assignment] "No one type argument for `_` makes `list[_]` accept `list[*]`"
    c: list[_] = unchecked
    reveal_type(c)  # revealed: list[Any]
```

## an empty value

an empty list has no element to give `_`. with `sound-types`, as by default, its type is
`list[Never]`

```toml
[analysis]
sound-types = true
```

```by
a: list[_] = []  # error: [invalid-assignment] "No one type argument for `_` makes `list[_]` accept `list[Never]`"
```

## the value is not held to the hole

what is left out is unknown until the value is read, so the value is inferred as it would be for any
other part of the annotation

```by
from collections import Counter, defaultdict

class Box[T]:
    init(let value: T)

a: Counter[_] = Counter("ab")
b: defaultdict[str, _] = defaultdict(int)
c: dict[_, _] = dict(zip([1], ["a"]))
d: list[Box[_]] = [Box(1)]
e: list[_ | None] = [1]
reveal_type(a)  # revealed: Counter[str]
reveal_type(b)  # revealed: defaultdict[str, int]
reveal_type(c)  # revealed: dict[int, str]
reveal_type(d)  # revealed: list[Box[1]]
reveal_type(e)  # revealed: list[int | None]
```

## an attribute

```by
from typing import ClassVar

class A:
    shared: ClassVar[list[_]] = [1]

    def fill(self):
        self.own: list[_] = ["a"]
        reveal_type(self.own)  # revealed: list[str]

reveal_type(A.shared)  # revealed: list[int]
```

## in the type arguments of an alias

```by
type ByName[T] = dict[str, T]

a: ByName[_] = {"a": 1}
reveal_type(a)  # revealed: dict[str, int]
```

## a bound that names the type parameter left out

```by
def both[A, B: A](a: A, b: B) -> (A, B):
    return (a, b)

reveal_type(both[_, str]("x", "y"))  # revealed: (str, str)
```

## a named tuple

the fields of a named tuple say which class it is, so none of them can be left out

```by
a: (x: _, y: str) = (1, "a")  # error: [invalid-type-form] "Nothing here gives the type argument `_` leaves out"
```

## a type parameter of the class around it is not a hole

`A[T]` inside `A` names the `T` the instance was given, and a call to it does not infer another

```by
class A[T]:
    init(let value: T)

    def again(self, value: T) -> A[T]:
        A[T]("a")  # error: [invalid-argument-type]
        return A[T](value)
```

## python files

a python file that reads its types explicitly has `_` too

```toml
[analysis]
explicit-gradual = true
```

```py
x: dict[str, _] = {"a": 1}
reveal_type(x)  # revealed: dict[str, int]
```

## an optional

the value says what is left out of `_?`, as it does for any other part of a type

```by
a: _? = 1
reveal_type(a)  # revealed: 1

def f(value: int?):
    b: _? = value
    reveal_type(b)  # revealed: int | None
```

## a whole type

`_` is one type argument, so it is not a type to declare something with

```by
a: _ = 1  # error: [invalid-type-form] "`_` leaves out a type argument, not a whole type"
```
