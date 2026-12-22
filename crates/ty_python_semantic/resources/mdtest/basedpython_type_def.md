# basedpython: `type def` type functions

a `type def` is a function from types to a type. it is applied with `[]` in a type expression, and
the application is evaluated by *executing the body* in a real python interpreter.

an application whose arguments are all known is evaluated (and memoized); one that still mentions a
type parameter stays symbolic until specialization. the body itself is not yet type-checked — see
`docs/basedpython/development/type-def-design.md` for the full design and what remains.

**these tests execute `python3`**, which must be on `PATH`. a type function is only executed when it
is first-party; setting `BY_NO_TYPE_FUNCTIONS` disables execution entirely.

## a type function is applied in a type expression

```by
type def F[X]:
    if X <= int:
        return int
    return str

def f(a: F[bool], b: F[float]):
    reveal_type(a)  # revealed: int
    reveal_type(b)  # revealed: str
```

## `<=` is subtyping, not a value comparison

`bool` is a subtype of `int`, `float` is not — the mro decides, not the numeric tower.

```by
type def IsInt[X]:
    if X <= int:
        return int
    return str

def f(a: IsInt[int], b: IsInt[bool], c: IsInt[str], d: IsInt[float]):
    reveal_type(a)  # revealed: int
    reveal_type(b)  # revealed: int
    reveal_type(c)  # revealed: str
    reveal_type(d)  # revealed: str
```

## a type function can build a union

```by
type def Opt[X]:
    return X | None

def f(a: Opt[int], b: Opt[str]):
    reveal_type(a)  # revealed: int | None
    reveal_type(b)  # revealed: str | None
```

## a literal argument carries its value

```by
type def Big[X]:
    if X.literal is not None and X.literal > 3:
        return str
    return int

def f(a: Big[9], b: Big[1]):
    reveal_type(a)  # revealed: str
    reveal_type(b)  # revealed: int
```

## returning `TypeError` reports the author's message

```by
type def Hashed[X]:
    if X.name == "list":
        return TypeError("a list is not hashable")
    return X

def f(a: Hashed[str]):
    reveal_type(a)  # revealed: str

# error: [invalid-type-form] "a list is not hashable"
def g(a: Hashed[list[int]]):
    reveal_type(a)  # revealed: list[int]
```

## a crash in the body is reported as a failure, not a wrong type

```by
type def Boom[X]:
    raise ValueError("author bug")

# error: [invalid-type-form] "could not be evaluated"
def f(a: Boom[int]):
    reveal_type(a)  # revealed: Unknown
```

## the body may do anything a python function may do

the language does not restrict a type function; the footgun belongs to the author.

```by
type def Imports[X]:
    import json
    import urllib.request

    return int if json.dumps([1]) == "[1]" else str

def f(a: Imports[bool]):
    reveal_type(a)  # revealed: int
```

## the name has no runtime existence

a `type def` is erased when transpiling, so naming one in a value position would emit python that
raises `NameError` — it is rejected, in either spelling.

```by
type def F[X]:
    return int

def f():
    # error: [invalid-type-form] "it can only be applied in a type expression, not used as a value"
    print(F)
    # error: [invalid-type-form] "can only be applied in a type expression"
    t = F[int]
```

## every annotation position is a type expression

an application is a type expression wherever an annotation is written, not only in a signature. a
variable annotation resolves the subscripted name in a type position too, so the value-position
rejection above must not fire on one.

```by
type def F[X]:
    if X <= int:
        return int
    return str

x: F[bool]

class Plain:
    y: F[str]

def f(p: Plain):
    reveal_type(x)  # revealed: int
    reveal_type(p.y)  # revealed: str
```

## a class type parameter defers the same way a function's does

```by
type def F[X] -> int | str:
    if X <= int:
        return int
    return str

class Holder[T]:
    x: F[T]

def unreduced[T](h: Holder[T]):
    # only the declared return is known until `T` is substituted
    reveal_type(h.x)  # revealed: int | str

def specialized(h: Holder[bool], i: Holder[str]):
    reveal_type(h.x)  # revealed: int
    reveal_type(i.x)  # revealed: str
```

## an application that still mentions a type parameter is deferred

`F[T]` cannot run — `T` is unknown until the call is specialized. it stays symbolic and behaves as
the declared return type, then re-runs against the substituted argument.

```by
type def F[X] -> int | str:
    if X <= int:
        return int
    return str

def generic[T](x: T) -> F[T]:
    raise NotImplementedError

def unreduced[T](x: F[T]):
    # unreduced: only the declared return is known
    reveal_type(x)  # revealed: int | str

def specialized():
    # the deferred application re-runs once `T` is substituted
    reveal_type(generic(True))  # revealed: int
    reveal_type(generic(1.5))  # revealed: str
```

## without a declared return type, the body says what an unreduced application is

the types the body can be seen to return stand in for a declared one. a rejection is not one of
them.

```by
type def G[X]:
    return int

type def Several[X]:
    if X <= int:
        return "small"
    if X <= str:
        return TypeError("no strings")
    return None

type def Computed[X]:
    return X.args[0]

def unreduced[T](x: G[T], y: Several[T], z: Computed[T]):
    reveal_type(x)  # revealed: int
    reveal_type(y)  # revealed: "small" | None
    reveal_type(z)  # revealed: Unknown
```

## a bound is a precondition, checked before the body runs

```by
type def Bounded[X: int]:
    return X

def ok(a: Bounded[bool]):
    reveal_type(a)  # revealed: bool

# error: [invalid-type-form] "argument 1 to `Bounded` is `str`, which is not assignable to its bound `int`"
def bad(a: Bounded[str]):
    reveal_type(a)  # revealed: Unknown
```

## a failed application degrades to the declared return, not `Unknown`

```by
type def Boom[X] -> int:
    raise ValueError("author bug")

# error: [invalid-type-form] "could not be evaluated"
def f(a: Boom[str]):
    reveal_type(a)  # revealed: int
```

## a type function can return one of its own arguments, exactly

the argument comes back by handle rather than by name, so a user-defined class survives — and so
does a specialization that a name could not carry.

```by
class MyClass: ...

type def Id[X]:
    return X

def f(a: Id[MyClass], b: Id[list[int]], c: Id[str]):
    reveal_type(a)  # revealed: MyClass
    reveal_type(b)  # revealed: list[int]
    reveal_type(c)  # revealed: str
```

## the body's own output cannot corrupt the result, and a one-line body works

```by
type def Loud[X]:
    print("this goes to stderr, not into the protocol")
    return int

type def OneLine[X]: return int

def f(a: Loud[str], b: OneLine[str]):
    reveal_type(a)  # revealed: int
    reveal_type(b)  # revealed: int
```

## the wrong number of type arguments is a diagnostic, not a crash

```by
type def Two[X, Y]:
    return X

# error: [invalid-type-form] "`Two` takes 2 type arguments, but 1 was given"
def few(a: Two[int]):
    reveal_type(a)  # revealed: Unknown

# error: [invalid-type-form] "`Two` takes 2 type arguments, but 3 were given"
def many(a: Two[int, str, bytes]):
    reveal_type(a)  # revealed: Unknown
```

## a type function cannot be used as a value

it only has meaning in a type expression: the declaration is erased when transpiling, so a value use
would raise `NameError` at runtime.

```by
type def F[X]:
    return int

def f():
    # error: [invalid-type-form] "can only be applied in a type expression"
    t = F[int]
    reveal_type(t)  # revealed: Unknown
```

## any type form may be returned

a returned value reads the way it would in a type position, so `1` is `Literal[1]` and the explicit
`Literal[...]` is optional. a generic form is rebuilt from its origin and arguments, so a
specialization is exact — including one built out of the type function's own argument.

```by
type def Bare[X]:
    return 1

type def Explicit[X]:
    from typing import Literal

    return Literal[1]

type def Text[X]:
    return "ok"

type def Several[X]:
    from typing import Literal

    return Literal[1, 2]

type def Listed[X]:
    return list[int]

type def Wrap[X]:
    return list[X]

type def Pair[X]:
    return tuple[X, str]

type def Maybe[X]:
    from typing import Optional

    return Optional[X]

def f(a: Bare[int], b: Explicit[int], c: Text[int], d: Several[int]):
    reveal_type(a)  # revealed: 1
    reveal_type(b)  # revealed: 1
    reveal_type(c)  # revealed: "ok"
    reveal_type(d)  # revealed: 1 | 2

def g(a: Listed[int], b: Wrap[str], c: Pair[int], d: Maybe[int]):
    reveal_type(a)  # revealed: list[int]
    reveal_type(b)  # revealed: list[str]
    reveal_type(c)  # revealed: (int, str)
    reveal_type(d)  # revealed: int | None
```

## a literal of any kind is its own type

```by
type def Float[X]:
    return 1.5

type def Bytes[X]:
    return b"\xff"

type def Complex[X]:
    return 2j

type def No[X]:
    return False

type def Nothing[X]:
    return None

def f(a: Float[int], b: Bytes[int], c: Complex[int], d: No[int], e: Nothing[int]):
    reveal_type(a)  # revealed: 1.5
    reveal_type(b)  # revealed: b"\xff"
    reveal_type(c)  # revealed: 2j
    reveal_type(d)  # revealed: False
    reveal_type(e)  # revealed: None
```

an integer the checker has no literal type for is an `int`:

```by
type def Huge[X]:
    return 2 ** 80

def g(a: Huge[int]):
    reveal_type(a)  # revealed: int
```

the body is ordinary code, so `|` between two integers is the operator:

```by
type def Or[X]:
    return 1 | 2

def h(a: Or[int]):
    reveal_type(a)  # revealed: 3
```

## a tuple, a callable or a special form may be returned

```by
from typing import Any, Never

type def Pair[X]:
    return (X, str)

type def Run[X]:
    return tuple[X, ...]

type def Empty[X]:
    return tuple[()]

type def Takes[X]:
    return Callable[[X], str]

type def TakesAny[X]:
    return Callable[..., X]

type def Dynamic[X]:
    return Any

type def Bottom[X]:
    return Never

type def Class[X]:
    return type[X]

def f(a: Pair[int], b: Run[int], c: Empty[int], d: Takes[int], e: TakesAny[int]):
    reveal_type(a)  # revealed: (int, str)
    reveal_type(b)  # revealed: (*: int)
    reveal_type(c)  # revealed: ()
    reveal_type(d)  # revealed: (int, /) -> str
    reveal_type(e)  # revealed: (...) -> int

def g(a: Dynamic[int], c: Class[int]):
    reveal_type(a)  # revealed: Any
    reveal_type(c)  # revealed: type[int]

def h(b: Bottom[int]):
    reveal_type(b)  # revealed: Never
```

## the body is basedpython

```by
type def Optional[X]:
    let result = X?
    return result

type def Function[X]:
    return (X) -> str

def f(a: Optional[int], b: Function[int]):
    reveal_type(a)  # revealed: int | None
    reveal_type(b)  # revealed: (int, /) -> str
```

## a named tuple is its fields

```by
type def Row[Schema]:
    import json
    from typing import NamedTuple

    kinds = {"integer": int, "string": str, "number": float}
    fields = json.loads(Schema.literal)
    return NamedTuple("Row", [(name, kinds[kind]) for name, kind in fields.items()])

def f(row: Row['{"id": "integer", "score": "number"}']):
    reveal_type(row.id)  # revealed: int
    reveal_type(row.score)  # revealed: float
```

## type arguments can be computed

a subscript in a body is one python evaluates, so what is between the brackets is code, not a type
expression.

```by
import json

type def Fields[Spec]:
    kinds = {"integer": int, "string": str}
    return tuple[tuple(kinds[v] for v in json.loads(Spec.literal).values())]

type def Mapped[X]:
    values = {"a": int, "b": bytes}
    return dict[str, values[X.literal]]

type def Values[X]:
    return list[X.args[1]?]

type def Sized[*Xs]:
    return list[len(Xs)]

def f(
    a: Fields['{"id": "integer", "name": "string"}'],
    b: Mapped["b"],
    c: Values[dict[str, int]],
    d: Sized[int, str],
):
    reveal_type(a)  # revealed: (int, str)
    reveal_type(b)  # revealed: dict[str, bytes]
    reveal_type(c)  # revealed: list[int | None]
    reveal_type(d)  # revealed: list[2]
```

an operator there is python's as well.

```by
from typing import Literal

type def Sum[X]:
    return list[1 | 2]

type def Either[X]:
    return list[Literal[1, 2]]

def g(a: Sum[int], b: Either[int]):
    reveal_type(a)  # revealed: list[3]
    reveal_type(b)  # revealed: list[1 | 2]
```

## a bound that takes only literals

`literal int` takes an argument that has a value, so the body can compute with it.

```by
type def Next[X: literal int]:
    return X.literal + 1

type def Upper[X: literal str]:
    return X.literal.upper()

def f(a: Next[4], b: Upper["a"]):
    reveal_type(a)  # revealed: 5
    reveal_type(b)  # revealed: "A"

# error: [invalid-type-form] "argument 1 to `Next` is `int`, which is not assignable to its bound `literal int`"
def g(a: Next[int]): ...

# error: [invalid-type-form] "argument 1 to `Next` is `"a"`, which is not assignable to its bound `literal int`"
def h(a: Next["a"]): ...
```

an argument that is a type parameter may turn out to be a literal. whether it is one is checked once
it is known, and the rest of the bound where it is written.

```by
class Box[N: int]:
    x: Next[N]
    y: Next[N + 4]

class Wrong[N: str]:
    # error: [invalid-type-form] "argument 1 to `Next` is `N`, which is not assignable to its bound `literal int`"
    x: Next[N]

def i(a: Box[3], b: Box[int]):
    reveal_type(a.x)  # revealed: 4
    reveal_type(a.y)  # revealed: 8
    reveal_type(b.x)  # revealed: Unknown

def following[N: int](n: N) -> Next[N]:
    raise NotImplementedError

def j(n: int):
    # error: [invalid-argument-type] "argument 1 to `Next` is `int`"
    following(n)
```

## a named tuple or a callable written in the body

```by
type def Row[X]:
    return (id: int, value: X)

type def Handler[*Xs]:
    return (*Xs, *, flag: bool) -> list[(int, /) -> None]

type def Visitor[X]:
    return (node: X, *rest: int, **options: str) -> bool

type def Anything[X]:
    return (...) -> X

def f(a: Row[str], b: Handler[int, str], c: Visitor[int], d: Anything[int]):
    reveal_type(a.id)  # revealed: int
    reveal_type(a.value)  # revealed: str
    reveal_type(b)  # revealed: (int, str, /, *, flag: bool) -> list[(int, /) -> None]
    reveal_type(c)  # revealed: (node: int, *rest: int, **options: str) -> bool
    reveal_type(d)  # revealed: (...) -> int
```

a class made in the body is not one the program has.

```by
type def Made[X]:
    class Inner: ...

    return Inner

# error: [invalid-type-form] "`Inner` is a class made in the body, which the program does not have"
def g(a: Made[int]): ...

type def Raises[X]:
    return (X) -> str raises ValueError

# error: [invalid-type-form] "its body could not be transpiled"
def h(a: Raises[int]): ...
```

## a generic alias is applied as an alias

```by
type Swapped[A, B] = dict[B, A]
type Nested[T] = list[list[T]]
type Maybe[T] = T | None
type Plain = list[int]

type def Applied[X]:
    return (Swapped[X, str], Nested[X], Maybe[X])

type def IsNested[X]:
    return X <= Nested

type def Extra[X]:
    return Plain[X]

def f(a: Applied[int], b: IsNested[list[list[str]]], c: IsNested[list[str]]):
    reveal_type(a)  # revealed: (dict[str, int], list[list[int]], int | None)
    reveal_type(b)  # revealed: True
    reveal_type(c)  # revealed: False

# error: [invalid-type-form] "`list[int]` takes no type arguments"
def g(a: Extra[int]): ...
```

## what one body does to python is not there for the next

```by
type def Precise[X]:
    import decimal

    decimal.getcontext().prec = 3
    return str(decimal.Decimal(1) / 3)

type def Plain[X]:
    import decimal

    return str(decimal.Decimal(1) / 3)

def f(a: Precise[int], b: Plain[int]):
    reveal_type(a)  # revealed: "0.333"
    reveal_type(b)  # revealed: "0.3333333333333333333333333333"
```

## the arguments of a tuple of any length

`X.args` has the same shape as `typing.get_args` gives.

```by
type def Element[X]:
    element, rest = X.args
    return element if rest == ... else None

type def Same[X]:
    return tuple[X.args]

type def IsText[X]:
    return X in {tuple[str, ...], tuple[()]}

def f(a: Element[tuple[int, ...]], b: Same[tuple[int, ...]], c: IsText[tuple[str, ...]], d: IsText[tuple[()]]):
    reveal_type(a)  # revealed: int
    reveal_type(b)  # revealed: (*: int)
    reveal_type(c)  # revealed: True
    reveal_type(d)  # revealed: True
```

## the arguments of a pack, a class object and a callable

```by
class Pack[*Ts]:
    pass

type def Args[X]:
    return tuple[X.args]

type def Repacked[X]:
    return Pack[X.args]

type def Returned[X]:
    parameters, returned = X.args
    return tuple[(*parameters, returned)]

type def Named[X]:
    return X.args

def f(
    a: Args[Pack[int, str]],
    b: Repacked[tuple[int, *tuple[str, ...]]],
    c: Args[type[int]],
    d: Returned[(int, str) -> bool],
):
    reveal_type(a)  # revealed: (int, str)
    reveal_type(b)  # revealed: Pack[*(int, *: str)]
    reveal_type(c)  # revealed: (int,)
    reveal_type(d)  # revealed: (int, str, bool)

# error: [invalid-type-form] "has a parameter that is passed by name, which `args` cannot give"
def g(a: Named[(*, x: int) -> bool]): ...
```

## a relation is the checker's own

```by
from typing import Protocol, Sized

class HasName(Protocol):
    name: str

class Person:
    name: str = ""

type def Holds[X, Y]:
    return X <= Y

def f(
    a: Holds[Person, HasName],
    b: Holds[int, HasName],
    c: Holds[list[int], Sized],
    d: Holds[list[bool], list[int]],
    e: Holds[bool, int],
    f: Holds[int, int | str],
    g: Holds[1, int],
):
    reveal_type(a)  # revealed: True
    reveal_type(b)  # revealed: False
    reveal_type(c)  # revealed: True
    reveal_type(d)  # revealed: False
    reveal_type(e)  # revealed: True
    reveal_type(f)  # revealed: True
    reveal_type(g)  # revealed: True
```

## a class is compared by what it is, not by its name

```by
type def IsRealPath[X]:
    import pathlib

    return X <= pathlib.Path

class Path: ...

def f(a: IsRealPath[Path]):
    reveal_type(a)  # revealed: False
```

## a generic class without arguments is any specialization of it

```by
type def IsList[X]:
    return X <= list

type def IsListOfInt[X]:
    return X <= list[int]

def f(a: IsList[list[int]], b: IsList[int], c: IsListOfInt[list[int]], d: IsListOfInt[list[str]]):
    reveal_type(a)  # revealed: True
    reveal_type(b)  # revealed: False
    reveal_type(c)  # revealed: True
    reveal_type(d)  # revealed: False
```

and it still is in a type an operator makes of it.

```by
class Box[T]:
    value: T

type def IsBoxOrNone[X]:
    return X <= (Box | None)

type def IsNoBox[X]:
    return X <= ~Box

def g(a: IsBoxOrNone[Box[int]], b: IsBoxOrNone[None], c: IsBoxOrNone[int], d: IsNoBox[Box[int]]):
    reveal_type(a)  # revealed: True
    reveal_type(b)  # revealed: True
    reveal_type(c)  # revealed: False
    reveal_type(d)  # revealed: False
```

## an argument equals the type it is

so it can be looked for in a set, or be the key of a dict.

```by
type def Simple[X]:
    return X in {int, str}

type def Same[X, Y]:
    return X == Y

type def IsOne[X]:
    return X == 1

type def Named[X]:
    return {int: "integer", str: "string", None: "nothing", list[int]: "integers"}[X]

def f(a: Simple[int], b: Simple[bytes], c: Same[1, 1], d: Same[1, 2], e: IsOne[1], f: IsOne[2]):
    reveal_type(a)  # revealed: True
    reveal_type(b)  # revealed: False
    reveal_type(c)  # revealed: True
    reveal_type(d)  # revealed: False
    reveal_type(e)  # revealed: True
    reveal_type(f)  # revealed: False

def g(a: Named[int], b: Named[None], c: Named[list[int]]):
    reveal_type(a)  # revealed: "integer"
    reveal_type(b)  # revealed: "nothing"
    reveal_type(c)  # revealed: "integers"
```

python has more than one unequal object for some types, such as `Literal[1, 2]` and
`Literal[1] | Literal[2]`. a set could only find one of them, so looking there is an error.

```by
from typing import Literal

type def InSet[X]:
    return X in {Literal[1, 2]}

type def InTuple[X]:
    return X in (Literal[1, 2],)

# error: [invalid-type-form] "`1 | 2` cannot be looked up in a set or a dict"
def h(a: InSet[1 | 2]): ...

def i(a: InTuple[1 | 2]):
    reveal_type(a)  # revealed: True
```

## the parts of an argument are types too

```by
from typing import Literal

class Point:
    x: int = 0
    y: str = ""

type def First[X]:
    return X.args[0]

type def Members[X]:
    return Literal[tuple(name for name in X.members if not name.startswith("_"))]

type def Field[X]:
    return X.members["y"]

type def Rejoined[X]:
    return tuple[X.union_members]

def f(a: First[dict[str, int]], b: Members[Point], c: Field[Point], d: Rejoined[int | str]):
    reveal_type(a)  # revealed: str
    reveal_type(b)  # revealed: "x" | "y"
    reveal_type(c)  # revealed: str
    reveal_type(d)  # revealed: (int, str)
```

## any type can be an argument

```by
from typing import Protocol

class HasName(Protocol):
    name: str

type def Id[X]:
    return X

def f(a: Id[(int) -> str], b: Id[HasName], c: Id[type[int]], d: Id[1.5], e: Id[(int, str)]):
    reveal_type(a)  # revealed: (int, /) -> str
    reveal_type(b)  # revealed: HasName
    reveal_type(c)  # revealed: type[int]
    reveal_type(d)  # revealed: 1.5
    reveal_type(e)  # revealed: (int, str)
```

## the body sees the names of its module

```by
import json
from collections import OrderedDict

class Base: ...
class Child(Base): ...

type Alias = int | str

KINDS = {"integer": int, "string": str}

def kind_of(name):
    return KINDS[name]

type def IsBase[X]:
    return X <= Base

type def MakesClass[X]:
    return list[Child]

type def MakesAlias[X]:
    return Alias

type def UsesHelper[X]:
    return kind_of(json.loads(X.literal))

type def MakesImported[X]:
    return OrderedDict[str, X]

def f(a: IsBase[Child], b: IsBase[int], c: MakesClass[int], d: MakesAlias[int]):
    reveal_type(a)  # revealed: True
    reveal_type(b)  # revealed: False
    reveal_type(c)  # revealed: list[Child]
    reveal_type(d)  # revealed: int | str

def g(a: UsesHelper['"integer"'], b: MakesImported[int]):
    reveal_type(a)  # revealed: int
    reveal_type(b)  # revealed: OrderedDict[str, int]
```

## the body sees what is in a class of its module

```by
from enum import Enum

class Color(Enum):
    RED = 1
    BLUE = 2

class Outer:
    limit = 3

    class Inner: ...

    type def Listed[X]:
        return list[X]

type def IsRed[X]:
    return X == Color.RED

type def Described[X]:
    return (X.literal.name, X.literal.value)

type def Within[X]:
    return (Outer.Inner, Outer.Listed[X])

type def Limit[X]:
    return Outer.limit

type def Missing[X]:
    return Outer.nothing

def f(a: IsRed[Color.RED], b: IsRed[Color.BLUE], c: Described[Color.BLUE], d: Within[int]):
    reveal_type(a)  # revealed: True
    reveal_type(b)  # revealed: False
    reveal_type(c)  # revealed: ("BLUE", 2)
    reveal_type(d)  # revealed: (Inner, list[int])

# error: [invalid-type-form] "`limit` is a value of a class"
def g(a: Limit[int]): ...

# error: [invalid-type-form] "`Outer` stands for a type here, and has no `nothing`"
def h(a: Missing[int]): ...
```

## the body sees the types of another module of the project

`models.by`:

```by
class User:
    name: str = ""

type def Listed[X]:
    return list[X]
```

`main.by`:

```by
import models
from models import Listed, User

type def IsUser[X]:
    return X <= User

type def ManyUsers[X]:
    return Listed[models.User]

def f(a: IsUser[User], b: ManyUsers[int]):
    reveal_type(a)  # revealed: True
    reveal_type(b)  # revealed: list[User]
```

## a type function can apply another, and itself

```by
type def Element[X]:
    if X <= list:
        return Element[X.args[0]]
    return X

type def Maybe[X]:
    return Element[X] | None

def f(a: Element[list[list[int]]], b: Maybe[list[str]]):
    reveal_type(a)  # revealed: int
    reveal_type(b)  # revealed: str | None
```

a rejection of the inner one rejects the outer one:

```by
type def NoStrings[X]:
    if X <= str:
        return TypeError("no strings")
    return X

type def Outer[X]:
    return list[NoStrings[X]]

# error: [invalid-type-form] "no strings"
def g(a: Outer[str]): ...
```

one that never ends is reported:

```by
type def Forever[X]:
    return Forever[X]

type def Deeper[X]:
    return Deeper[list[X]]

# error: [invalid-type-form] "it applies itself to the same type arguments"
def h(a: Forever[int]): ...

# error: [invalid-type-form] "it makes more than 100 applications inside one another"
def i(a: Deeper[int]): ...
```

## a result outside the declared return type is reported

generic code is checked against the declared return type before an application is evaluated, so a
result outside it would make what was checked there wrong.

```by
type def Wrong[X] -> int:
    return str

# error: [invalid-type-form] "it returned `str`, which is not assignable to its declared return type `int`"
def f(a: Wrong[bool]):
    reveal_type(a)  # revealed: int
```

## a call whose type arguments are rejected is reported

```by
type def NoStrings[X] -> object:
    if X <= str:
        return TypeError("no strings")
    return X

def make[T](x: T) -> NoStrings[T]:
    raise NotImplementedError

def f(anything: Any):
    reveal_type(make(1))  # revealed: 1
    # error: [invalid-argument-type] "no strings"
    make("a")
    # ok
    make(anything)
```

## a type parameter can have a default

```by
type def Pair[X, Y = int]:
    return (X, Y)

def f(a: Pair[str], b: Pair[str, bytes]):
    reveal_type(a)  # revealed: (str, int)
    reveal_type(b)  # revealed: (str, bytes)

# error: [invalid-type-form] "`Pair` takes at most 2 type arguments, but 3 were given"
def g(a: Pair[int, int, int]): ...
```

## a pack is a python tuple of its types

```by
type def Last[*Xs]:
    return Xs[-1]

type def Reversed[X, *Xs]:
    return (*reversed(Xs), X)

def f(a: Last[int, str], b: Reversed[int, str, bytes], c: Reversed[int], d: Last[*(int, str)]):
    reveal_type(a)  # revealed: str
    reveal_type(b)  # revealed: (bytes, str, int)
    reveal_type(c)  # revealed: (int,)
    reveal_type(d)  # revealed: str

# error: [invalid-type-form] "`Reversed` takes at least 1 type argument, but 0 were given"
def g(a: Reversed[*()]): ...

type def Integers[*Xs: int]:
    return True

def h(a: Integers[int, bool]):
    reveal_type(a)  # revealed: True

# error: [invalid-type-form] "argument 2 to `Integers` is `str`, which is not assignable to its bound `int`"
def i(a: Integers[int, str]): ...
```

a pack that mentions a type parameter is deferred like any argument:

```by
type def Count[*Xs] -> int:
    return len(Xs)

def count[*Ts](*args: *Ts) -> Count[*Ts]:
    raise NotImplementedError

def k():
    reveal_type(count(1, "a", None))  # revealed: 3
```

a type parameter after a pack can have a default.

```by
type def Ended[*Xs, Y = int]:
    return (Xs, Y)

def j(a: Ended[*()], b: Ended[str], c: Ended[str, bytes]):
    reveal_type(a)  # revealed: ((), int)
    reveal_type(b)  # revealed: ((), str)
    reveal_type(c)  # revealed: ((str,), bytes)
```

## a bound can mention another type parameter

```by
type def Narrower[X, Y: X]:
    return Y

def f(a: Narrower[int, bool]):
    reveal_type(a)  # revealed: bool

# error: [invalid-type-form] "argument 2 to `Narrower` is `str`, which is not assignable to its bound `int`"
def g(a: Narrower[int, str]): ...
```

## a class is invariant in what it applies a type function to

```by
type def IsInt[X] -> int | str:
    return int if X <= int else str

class Source[T]:
    def get(self) -> IsInt[T]:
        raise NotImplementedError

def f(source: Source[int]):
    # error: [invalid-assignment]
    a: Source[object] = source
    b: Source[int] = source
```

## a subclass can declare a type function of the same name

```by
class Base:
    type def Item[X]:
        return X

class Derived(Base):
    type def Item[X, Y]:
        return dict[X, Y]

def f(a: Base.Item[int], b: Derived.Item[int, str]):
    reveal_type(a)  # revealed: int
    reveal_type(b)  # revealed: dict[int, str]
```

## type parameters on lines of their own

```by
type def F[
    X,
    Y,
]: return dict[X, Y]

def f(a: F[int, str]):
    reveal_type(a)  # revealed: dict[int, str]
```
