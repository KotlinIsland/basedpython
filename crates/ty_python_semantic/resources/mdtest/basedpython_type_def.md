# basedpython: `type def` type functions

a `type def` is a function from types to a type. it is applied with `[]` in a type expression, and
the application is evaluated by *executing the body* in a real python interpreter.

an application whose arguments are all known is evaluated (and memoized); one that still mentions a
type parameter stays symbolic until specialization. the body is checked as any function is, with a
`TypeInfo` for each type parameter, and what it returns is checked by the type it names — see
`docs/development/type-def-design.md` for the full design and what remains.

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

## an unreduced application of a body that names a generic without its arguments

`list` is `list[*]` in the type the body names, as it is in the type the body returns.

```by
type def Listed[X]:
    return list

def f[T](x: T, unreduced: Listed[T], reduced: Listed[int]):
    reveal_type(unreduced)  # revealed: list[*]
    reveal_type(reduced)  # revealed: list[*]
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
    return (*: X)

type def Empty[X]:
    return tuple[()]

type def Takes[X]:
    return Callable[[X], str]

type def TakesAny[X]:
    return Callable[dynamic, X]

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
    reveal_type(d)  # revealed: (int) -> str
    reveal_type(e)  # revealed: Callable[Any, int]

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
    reveal_type(b)  # revealed: (int) -> str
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

it takes one value. a union of literals has none the body could read, and nor has a string of which
only a part is known.

```by
from typing import LiteralString

type Number = literal int

type def Same[X: (literal int) | (literal str)]:
    return X.literal

type def Total[*Xs: Number]:
    return sum(X.literal for X in Xs)

type def Either[X: literal int | None]:
    return X.union_members is not None

def k(a: Same[1], b: Same["a"], c: Total[1, 2], d: Either[1 | None]):
    reveal_type(a)  # revealed: 1
    reveal_type(b)  # revealed: "a"
    reveal_type(c)  # revealed: 3
    reveal_type(d)  # revealed: True

# error: [invalid-type-form] "argument 1 to `Next` is `1 | 2`, which is not the one value its bound `literal int` takes"
def l(a: Next[1 | 2]): ...

# error: [invalid-type-form] "argument 1 to `Upper` is `LiteralString`, which is not the one value its bound"
def m(a: Upper[LiteralString]): ...

# error: [invalid-type-form] "argument 1 to `Same` is `1 | "a"`, which is not the one value its bound"
def n(a: Same[1 | "a"]): ...

# error: [invalid-type-form] "argument 2 to `Total` is `2 | 3`, which is not the one value its bound"
def o(a: Total[1, 2 | 3]): ...
```

nor has a type with no value, or an enum with one member, which is not a literal.

```by
from enum import IntEnum
from typing import Never

class One(IntEnum):
    ONLY = 1

# error: [invalid-type-form] "argument 1 to `Next` is `Never`, which is not the one value its bound `literal int` takes"
def p(a: Next[Never]): ...

# error: [invalid-type-form] "argument 1 to `Next` is `One`, which is not the one value its bound `literal int` takes"
def q(a: Next[One]): ...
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
    reveal_type(b)  # revealed: (int, str, *, flag: bool) -> list[(int) -> None]
    reveal_type(c)  # revealed: (node: int, *rest: int, **options: str) -> bool
    reveal_type(d)  # revealed: (...) -> int
```

`*dynamic` leaves the number of elements or arguments unchecked, and `*: dynamic` is any number of
unchecked ones.

```by
type def Rest[X]:
    return (X, *dynamic)

type def RestOfTuple[X]:
    return tuple[X, *dynamic]

type def Many[X]:
    return (X, *: dynamic)

type def Unchecked[X]:
    return (int, *: *dynamic, **: **dynamic) -> X

type def AnyNumber[X]:
    return (int, *: dynamic, **: dynamic) -> X

def h(a: Rest[int], b: RestOfTuple[int], c: Many[int], d: Unchecked[str], e: AnyNumber[str]):
    reveal_type(a)  # revealed: (int, *Any)
    reveal_type(b)  # revealed: (int, *Any)
    reveal_type(c)  # revealed: (int, *: Any)
    reveal_type(d)  # revealed: (int, *args: *Any, **kwargs: **Any) -> str
    reveal_type(e)  # revealed: (int, *args: Any, **kwargs: Any) -> str
```

a class made in the body is not one the program has.

```by
type def Made[X]:
    class Inner: ...

    # error: [invalid-explicit-return] "A `type def` returns a type: `<class 'Inner'>` is not a type"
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
    # error: [not-subscriptable]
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
    return X in {(*: str), tuple[()]}

def f(a: Element[(*: int)], b: Same[(*: int)], c: IsText[(*: str)], d: IsText[tuple[()]]):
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
    b: Repacked[(int, *: str)],
    c: Args[type[int]],
    d: Returned[(int, str) -> bool],
):
    reveal_type(a)  # revealed: (int, str)
    reveal_type(b)  # revealed: Pack[int, *=str]
    reveal_type(c)  # revealed: (int,)
    reveal_type(d)  # revealed: (int, str, bool)

# error: [invalid-type-form] "has a parameter that is passed by name, which `args` cannot give"
def g(a: Named[(*, x: int) -> bool]): ...
```

the parameters of `(...) -> X` are `...`, and the unchecked ones of `Callable[dynamic, X]` are
`dynamic`. each makes the same callable again.

```by
from typing import Callable

type def Parameters[X]:
    parameters, returned = X.args
    return "any" if parameters == ... else "unchecked" if parameters == dynamic else "listed"

type def Returning[X, R]:
    parameters, returned = X.args
    return Callable[parameters, R]

def f(
    a: Parameters[(...) -> int],
    b: Parameters[Callable[dynamic, int]],
    c: Parameters[(dynamic) -> int],
    d: Returning[(...) -> int, str],
    e: Returning[Callable[dynamic, int], str],
    g: Returning[(int) -> int, str],
):
    reveal_type(a)  # revealed: "any"
    reveal_type(b)  # revealed: "unchecked"
    reveal_type(c)  # revealed: "listed"
    reveal_type(d)  # revealed: (...) -> str
    reveal_type(e)  # revealed: Callable[Any, str]
    reveal_type(g)  # revealed: (int) -> str
```

the parameters need no name of their own.

```by
type def Again[X]:
    return Callable[X.args[0], X.args[1]]

def g(a: Again[Callable[dynamic, int]], b: Again[(int, str) -> int], c: Again[(int, *: str) -> int]):
    reveal_type(a)  # revealed: Callable[Any, int]
    reveal_type(b)  # revealed: (int, str) -> int
    reveal_type(c)  # revealed: (int, *args: str) -> int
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

## an operator between types

`|`, `&` and `~` make a type, and an ordering is subtyping, whichever of the operands is an argument
and where none of them is.

```by
from typing import Sized

type def Both[X]:
    return (int & Sized, int & str)

type def Not[X]:
    return ~int

type def Ordered[X]:
    return (bool <= int, int < object, int < int, object > int, int >= bool, int <= str)

type def Chained[X]:
    return (bool <= X <= object, bool <= str <= object)

type def Tuples[X]:
    return (int, str) | None

type def Literals[X]:
    return int | "a"

type def NotNone[X]:
    return X & ~None

def f(a: Both[int], b: Not[int], c: Ordered[int], d: Chained[int]):
    reveal_type(a)  # revealed: (int & Sized, Never)
    reveal_type(b)  # revealed: not int
    reveal_type(c)  # revealed: (True, True, False, True, True, False)
    reveal_type(d)  # revealed: (True, False)

def g(a: Tuples[int], b: Literals[int], c: NotNone[int | None]):
    reveal_type(a)  # revealed: (int, str) | None
    reveal_type(b)  # revealed: int | "a"
    reveal_type(c)  # revealed: int
```

a class of the project, a generic alias and a special form are types like any other.

```by
from typing import Any, Literal, Sized

class Base: ...
class Child(Base): ...

type def Project[X]:
    return (Base & int, int | Base, Base | None, ~Base)

type def ProjectOrdered[X]:
    return (Child <= Base, Base <= Child, Child <= object, int <= Base)

type def Aliases[X]:
    return (list[int] & Sized, dict[str, int] | "a", Literal[1] | str, ~list[int])

type def Forms[X]:
    return (Literal[1] <= int, list[bool] <= list[int], list[int] <= Sized, int <= Any)

def h(a: Project[int], b: ProjectOrdered[int], c: Aliases[int], d: Forms[int]):
    reveal_type(a)  # revealed: (Base & int, int | Base, Base | None, not Base)
    reveal_type(b)  # revealed: (True, False, True, False)
    reveal_type(c)  # revealed: (list[int], dict[str, int] | "a", 1 | str, not list[int])
    reveal_type(d)  # revealed: (True, False, True, False)
```

## an operator between types, anywhere in the body

```by
from typing import Sized

type def Nested[X]:
    def both(t):
        return t & Sized

    either = lambda t: t | None
    listed = tuple(~t for t in (int, X) if t <= object)
    match X:
        case t if int <= t:
            guarded = "guarded"
        case _:
            guarded = "not guarded"
    return (both(int), either(int), listed, guarded, f"{int <= object}")

def f(a: Nested[int]):
    reveal_type(a)  # revealed: (int & Sized, int | None, (not int, not int), "guarded", "True")
```

`|=` and `&=` do what the operator does to a name, an attribute or an item.

```by
type def Augmented[X]:
    class Holder:
        kept = int

    name = int
    name |= None
    X &= ~None
    Holder.kept &= Sized
    kinds = {"a": int}
    kinds["a"] |= bytes
    return (name, X, Holder.kept, kinds["a"])

def g(a: Augmented[int | None]):
    reveal_type(a)  # revealed: (int | None, int, int & Sized, int | bytes)
```

each operand is evaluated once and in the order it is written, and a comparison stops where python
stops it.

```by
type def Evaluated[X]:
    seen = []

    def see(name, value):
        seen.append(name)
        return value

    kinds = {"k": int}
    see("a", bool) <= see("b", int) <= see("c", str) <= see("d", object)
    see("e", kinds)[see("f", "k")] |= see("g", None)
    return ("".join(seen), kinds["k"])

def h(a: Evaluated[int]):
    reveal_type(a)  # revealed: ("abcefg", int | None)
```

a function of the module is ordinary code, whoever calls it, so only the types a body hands it have
these operators.

```by
def both(left, right):
    return left & right

type def Helped[X]:
    return both(X, Sized)

type def Unhelped[X]:
    # error: [invalid-argument-type]
    return both(int, str)

def i(a: Helped[int]):
    reveal_type(a)  # revealed: int & Sized

# error: [invalid-type-form] "TypeError: unsupported operand type(s) for &: 'type' and 'type'"
def j(a: Unhelped[int]): ...
```

## an operator python has is python's

```by
type def Values[X]:
    return (1 | 2, 6 & 3, ~5, 1 < 2 <= 2, "a" < "b")

type def Collections[X]:
    merged = {"a": 1} | {"b": 2}
    kept = {1, 2} & {2, 3}
    kept |= {4}
    return (len(merged), sum(kept), {1} < {1, 2}, {1} <= {2})

type def Flags[X]:
    import re

    return (re.IGNORECASE | re.MULTILINE) == re.compile("", re.I | re.M).flags & ~re.UNICODE

def f(a: Values[int], b: Collections[int], c: Flags[int]):
    reveal_type(a)  # revealed: (3, 2, -6, True, True)
    reveal_type(b)  # revealed: (2, 6, True, False)
    reveal_type(c)  # revealed: True
```

a class whose metaclass has the operator decides what it does, errors included.

```by
type def Joined[X]:
    class Meta(type):
        def __and__(cls, other):
            return "joined"

    class Joins(metaclass=Meta): ...

    return Joins & int

type def Refused[X]:
    class Meta(type):
        def __and__(cls, other):
            raise TypeError("not with me")

    class Refuses(metaclass=Meta): ...

    return Refuses & int

def g(a: Joined[int]):
    reveal_type(a)  # revealed: "joined"

# error: [invalid-type-form] "TypeError: not with me"
def h(a: Refused[int]): ...
```

where python has no operator, plain values such as `None` and `3` do not get one from the types they
name, since a body that compares the two has made a mistake. nor does something that is no type.

```by
type def Text[X]:
    # error: [unsupported-operator]
    return "a" | None

type def Small[X]:
    return X.literal <= 3

type def Set[X]:
    # error: [unsupported-operator]
    return {1} & int

# snapshot: invalid-type-form
def i(a: Text[int]): ...
```

```snapshot
error[invalid-type-form]: `Text` could not be evaluated: Traceback (most recent call last):
  File "<type def Text>", line 2, in __by_type_fn__
    return "a" | None
           ~~~~^~~~~~
TypeError: unsupported operand type(s) for |: 'str' and 'NoneType'
  --> src/mdtest_snippet.by:54:10
   |
54 | def i(a: Text[int]): ...
   |          ^^^^^^^^^
```

```by
# error: [invalid-type-form] "TypeError: '<=' not supported between instances of 'NoneType' and 'int'"
def j(a: Small[int]): ...

# error: [invalid-type-form] "TypeError: unsupported operand type(s) for &: 'set' and 'type'"
def k(a: Set[int]): ...
```

a class made in the body, a member of an enum made there and a class no stub has are no types the
checker knows, so python's error is the one the body gets, and can catch.

```by
type def MadeClass[X]:
    class A: ...

    try:
        # error: [unsupported-operator]
        return A < 3
    except TypeError:
        return "caught"

type def MadeMember[X]:
    import enum

    class C(enum.Enum):
        A = 1
        B = 2

    try:
        return C.A | C.B
    except TypeError:
        return "caught"

type def Unstubbed[X]:
    try:
        return X < type(iter([]))
    except TypeError:
        return "caught"

type def Uncaught[X]:
    class A: ...

    # error: [unsupported-operator]
    return ~A

def l(a: MadeClass[int], b: MadeMember[int], c: Unstubbed[int]):
    reveal_type(a)  # revealed: "caught"
    reveal_type(b)  # revealed: "caught"
    reveal_type(c)  # revealed: "caught"

# error: [invalid-type-form] "TypeError: bad operand type for unary ~: 'type'"
def m(a: Uncaught[int]): ...
```

an object of the body is asked nothing but what python asks it, and an argument leaves an operator
to an object that has the reflected one.

```by
type def Unasked[X]:
    class Raises:
        # error: [override-raise]
        def __getattribute__(self, name):
            raise RuntimeError(name)

    try:
        # error: [unsupported-operator]
        return Raises() < 3
    except TypeError:
        return "caught"

type def Reflected[X]:
    class Reflects:
        def __gt__(self, other):
            return "greater"

        def __ror__(self, other):
            return "or"

    return (X < Reflects(), X | Reflects())

type def List[X]:
    return X < [1]

def n(a: Unasked[int], b: Reflected[int]):
    reveal_type(a)  # revealed: "caught"
    reveal_type(b)  # revealed: ("greater", "or")

# error: [invalid-type-form] "TypeError: '<' not supported between instances of 'TypeInfo' and 'list'"
def o(a: List[int]): ...
```

nothing else in the body can tell that its operators work on types: not a namespace a metaclass
makes, a warning, an annotation or a deep recursion.

```by
type def Namespace[X]:
    import collections

    class Meta(type):
        @classmethod
        # error: [incompatible-method-override]
        def __prepare__(cls, name, bases):
            return collections.defaultdict(lambda: 7)

        def __new__(cls, name, bases, namespace):
            return namespace["a"]

    class A(metaclass=Meta):
        # error: [unresolved-reference]
        a = missing | 8

    return A

type def Warned[X]:
    import linecache
    import warnings

    class Warns:
        def __or__(self, other):
            warnings.warn("careful", stacklevel=2)
            return self

    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        Warns() | 1
        return linecache.getline(caught[0].filename, caught[0].lineno).strip()

type def Annotated[X]:
    import sys

    def f(a: int | None): ...

    if sys.version_info < (3, 14):
        return "int | None"
    import annotationlib

    return annotationlib.get_annotations(f, format=annotationlib.Format.STRING)["a"]

type def Recursive[X]:
    class Counts:
        def __init__(self, left):
            self.left = left

        def __lt__(self, other):
            return self.left == 0 or Counts(self.left - 1) < other

    return Counts(3000) < 1

def p(a: Namespace[int], b: Warned[int], c: Annotated[int], d: Recursive[int]):
    reveal_type(a)  # revealed: 15
    reveal_type(b)  # revealed: "Warns() | 1"
    reveal_type(c)  # revealed: "int | None"
    reveal_type(d)  # revealed: True
```

## an operator can be used any number of times

```by
class Box[T]:
    value: T

type def Accumulated[X]:
    name = int
    for i in range(200):
        name |= (i,)
    return len(name.union_members)

type def Kept[X]:
    boxes = Box
    for i in range(200):
        boxes = boxes | (i,)
    return X <= boxes

type def Nested[X]:
    for i in range(200):
        X = (X,)
    return X

def f(a: Accumulated[int], b: Kept[Box[int]]):
    reveal_type(a)  # revealed: 201
    reveal_type(b)  # revealed: True

# error: [invalid-type-form] "it makes a type that is nested too deeply for the checker"
def g(a: Nested[int]): ...
```

## a type is neither true nor false

```by
type def If[X]:
    # error: [unsupported-bool-conversion]
    if X:
        return int
    return str

type def Not[X]:
    # error: [unsupported-bool-conversion]
    return not X

type def And[X]:
    # error: [unsupported-bool-conversion]
    return X and str

type def Or[X]:
    # error: [unsupported-bool-conversion]
    return X or str

type def Any[*Xs]:
    return any(Xs)

type def While[X]:
    # error: [unsupported-bool-conversion]
    while X:
        return int

type def Made[X]:
    # error: [unsupported-bool-conversion]
    return int if ~int else str

# error: [invalid-type-form] "TypeError: `int` is a type, which is neither true nor false. compare it with `==` or `<=`, and combine types with `|`, `&` and `~`"
def a(x: If[int]): ...

# error: [invalid-type-form] "`int` is a type, which is neither true nor false"
def b(x: Not[int]): ...

# error: [invalid-type-form] "`int` is a type, which is neither true nor false"
def c(x: And[int]): ...

# error: [invalid-type-form] "`int` is a type, which is neither true nor false"
def d(x: Or[int]): ...

# error: [invalid-type-form] "`int` is a type, which is neither true nor false"
def e(x: Any[int, str]): ...

# error: [invalid-type-form] "`int` is a type, which is neither true nor false"
def f(x: While[int]): ...

# error: [invalid-type-form] "`not int` is a type, which is neither true nor false"
def g(x: Made[int]): ...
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

a class without arguments is also what a set or a dict holds it as, whatever its type parameters
are, and it can be given them.

```by
from collections.abc import Sequence

class Reader[in T]:
    def read(self, value: T): ...

type def Name[X]:
    return {Sequence: "sequence", frozenset: "frozenset", Reader: "reader", tuple: "tuple"}[X]

type def IsSequence[X]:
    return X in {Sequence, str}

type def OfInt[X]:
    return X[int]

def h(a: Name[Sequence], b: Name[frozenset], c: Name[Reader], d: Name[tuple]):
    reveal_type(a)  # revealed: "sequence"
    reveal_type(b)  # revealed: "frozenset"
    reveal_type(c)  # revealed: "reader"
    reveal_type(d)  # revealed: "tuple"

def i(a: IsSequence[Sequence], b: IsSequence[Sequence[int]]):
    reveal_type(a)  # revealed: True
    reveal_type(b)  # revealed: False

def j(a: OfInt[Sequence], b: OfInt[frozenset], c: OfInt[Reader]):
    reveal_type(a)  # revealed: Sequence[int]
    reveal_type(b)  # revealed: frozenset[int]
    reveal_type(c)  # revealed: Reader[int]

# error: [invalid-type-form] "`Sequence[str]` takes no type arguments"
def k(a: OfInt[Sequence[str]]): ...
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
    reveal_type(a)  # revealed: (int) -> str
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
    # error: [missing-attribute]
    return Outer.nothing

type def Asked[X]:
    # error: [missing-attribute]
    return Outer.members

def f(a: IsRed[Color.RED], b: IsRed[Color.BLUE], c: Described[Color.BLUE], d: Within[int]):
    reveal_type(a)  # revealed: True
    reveal_type(b)  # revealed: False
    reveal_type(c)  # revealed: ("BLUE", 2)
    reveal_type(d)  # revealed: (Inner, list[int])

# error: [invalid-type-form] "`limit` is a value of a class"
def g(a: Limit[int]): ...

# error: [invalid-type-form] "`Outer` stands for a type here, and has no `nothing`"
def h(a: Missing[int]): ...

# error: [invalid-type-form] "`Outer` stands for a type here, and has no `members`. write `TypeInfo.of(Outer).members`"
def i(a: Asked[int]): ...
```

an argument is not the class it is a type of: what an instance of it has is in `members`.

```by
type def Red[X]:
    # error: [missing-attribute]
    return X.RED

# error: [invalid-type-form] "AttributeError: 'TypeInfo' object has no attribute 'RED'"
def j(a: Red[Color]): ...
```

## a class of the module is a class in the body

it is not a type to ask questions of, as an argument is, and does what `int` does there.

```by
from collections.abc import Callable
from typing import NamedTuple, Optional, get_args, get_origin

class Base:
    class Inner: ...

class Child(Base): ...

class Number(int): ...

class Box[T]:
    value: T

type def Names[X]:
    return (Base.__name__, Base.Inner.__qualname__, bool(Base), isinstance(Base, type))

type def Related[X]:
    return (
        issubclass(Child, Base),
        issubclass(Base, Child),
        issubclass(Number, int),
        issubclass(Base, int),
        issubclass(int, Base),
    )

type def Applied[X]:
    return (list[Base], type[Base], Optional[Base], Callable[[Base], Child], Box[Base])

type def Parts[X]:
    return (get_origin(Box[int]) == Box, get_args(Box[int]) == (int,))

type def Row[X]:
    class Row(NamedTuple):
        base: Base
        child: Child | None

    return Row

def f(a: Names[int], b: Related[int], c: Applied[int], d: Parts[int], e: Row[int]):
    reveal_type(a)  # revealed: ("Base", "Base.Inner", True, True)
    reveal_type(b)  # revealed: (True, False, True, False, False)
    reveal_type(c)  # revealed: (list[Base], type[Base], Base | None, (Base) -> Child, Box[Base])
    reveal_type(d)  # revealed: (True, True)
    reveal_type(e.child)  # revealed: Child | None
```

it equals the class it is and the argument that is an instance of it, and can be looked for in a set
as they can.

```by
Int = int

type def Equal[X]:
    return (X == Base, Base == X, X in {int, Base}, {Base: 1}[X], Base == Child)

type def Specialized[X]:
    return (X == Box[int], X in {Box[int]}, X in {Box[str]}, X in {Box})

type def InUnion[X]:
    return (X in {int | Base}, X in {Base | int}, X in {Base | str})

type def SameAsInt[X]:
    return (Int == int, X in {Int}, {int: 1}[Int], len({Int, int}))

def g(a: Equal[Base], b: Specialized[Box[int]], c: InUnion[int | Base], d: SameAsInt[int]):
    reveal_type(a)  # revealed: (True, True, True, 1, False)
    reveal_type(b)  # revealed: (True, True, False, False)
    reveal_type(c)  # revealed: (True, True, False)
    reveal_type(d)  # revealed: (True, True, 1, 1)
```

a generic alias with its type arguments is the type it names, and so is a class whose type parameter
has a default, however either is written.

```by
class Two[T, U = int]:
    first: T
    second: U

type Same[T] = dict[T, T]
type Named[T] = dict[str, T]
type Pair[T] = Two[T, T]

type def Alias[X]:
    return (Named[X], X == int, Named[int] == dict[str, int], Named[int] != dict[str, int])

type def InAliases[X]:
    return (X in {Same[str]}, X in {Named[str]}, X in {Named[int]}, {Same[str]: "found"}.get(X))

type def Default[X]:
    return (X in {Two[int]}, X in {Pair[int]}, X in {Two[str]}, len({Two[str], Two[str, int]}))

def j(a: Alias[int], b: InAliases[dict[str, str]], c: Default[Two[int, int]]):
    reveal_type(a)  # revealed: (dict[str, int], True, True, False)
    reveal_type(b)  # revealed: (True, True, False, "found")
    reveal_type(c)  # revealed: (True, True, False, 1)
```

a protocol or a `TypedDict` equals another with the same members, and is found as that.

```by
from typing import Protocol, TypedDict

class HasName(Protocol):
    name: str

class Titled(Protocol):
    name: str

class HasAge(Protocol):
    age: int

class Keyed(TypedDict):
    a: int

class Line(TypedDict):
    a: int

type def Structural[X, Y]:
    return (X == Titled, X in {Titled}, X in {HasAge}, Titled in {HasName}, Y == Line, Y in {Line})

def k(a: Structural[HasName, Keyed]):
    reveal_type(a)  # revealed: (True, True, False, True, True, True)
```

it has its docstring, and a class in it can be private.

```by
class Documented:
    """what it is"""

    class _Hidden: ...

type def Read[X]:
    # error: [used-underscore-name]
    return (Documented.__doc__, Base.__doc__, Documented._Hidden)

type def Joined[X]:
    # error: [unsupported-operator]
    return Base | {1}

type def Iterated[X]:
    # error: [invalid-argument-type]
    return tuple(Base)

def l(a: Read[int]):
    reveal_type(a)  # revealed: ("what it is", None, _Hidden)

# error: [invalid-type-form] "TypeError: unsupported operand type(s) for |: 'type' and 'set'"
def m(a: Joined[int]): ...

# error: [invalid-type-form] "TypeError: 'type' object is not iterable"
def n(a: Iterated[int]): ...
```

the body does not run the module, so there is no class to make an instance or a subclass of.

```by
type def Instance[X]:
    # error: [invalid-explicit-return]
    return Base()

type def Subclass[X]:
    class Made(Base): ...

    return X

# error: [invalid-type-form] "`Base` stands for a type here, and cannot be called"
def h(a: Instance[int]): ...

# error: [invalid-type-form] "`Base` stands for a type here, and cannot be a base"
def i(a: Subclass[int]): ...
```

## a class of the module with the name of one in `typing`

```by
class Callable:
    b: int = 1

class Union[T]:
    value: T

type def Named[X]:
    return (Callable, Union[int], X == Callable)

def f(a: Named[Callable]):
    reveal_type(a)  # revealed: (Callable, Union[int], True)
```

## a member of an enum of the module

it has a name, a value, and the truth the member has.

```by
from enum import Enum, IntEnum, IntFlag

class Color(Enum):
    RED = 1
    NONE = None

class Level(IntEnum):
    LOW = 0
    HIGH = 1

class Permission(IntFlag):
    READ = 1
    WRITE = 2

type def Described[X]:
    return (Color.RED.name, Color.RED.value, Color.NONE.value)

type def Compared[X]:
    return (X == Color.RED, X.literal == Color.RED, X in {Color.RED}, isinstance(Color.RED, Color))

type def Truth[X]:
    return (bool(Color.NONE), bool(Level.LOW), "high" if X.literal else "low")

type def Joined[X]:
    return (Color.RED | None, ~Color.RED)

def f(a: Described[int], b: Compared[Color.RED], c: Truth[Level.HIGH], d: Joined[int]):
    reveal_type(a)  # revealed: ("RED", 1, None)
    reveal_type(b)  # revealed: (True, True, True, True)
    reveal_type(c)  # revealed: (True, False, "high")
    reveal_type(d)  # revealed: (Color.RED | None, not Color.RED)
```

a value that is a tuple or a class is one too.

```by
class Base: ...

class Mixed(Enum):
    TUPLE = (1, ("a", None))
    CLASS = Base
    BUILTIN = int
    LIST = [1]

type def Values[X]:
    return (Mixed.TUPLE.value, Mixed.CLASS.value, Mixed.CLASS.value == Base, Mixed.BUILTIN.value === int)

type def Unknown[X]:
    # error: [invalid-explicit-return] "`list[int]` is not a type"
    return Mixed.LIST.value

def i(a: Values[int]):
    reveal_type(a)  # revealed: ((1, ("a", None)), Base, True, True)

# error: [invalid-type-form] "the checker only knows that the value of `Mixed.LIST` is a `list[int]`"
def j(a: Unknown[int]): ...
```

it is an instance of what the enum inherits from, and is written as python writes it.

```by
class Word(str, Enum):
    A = "a"

class Loud(Enum):
    A = "a"

    def __str__(self) -> str:
        return "loud"

type def Instances[X]:
    return (isinstance(Level.LOW, int), isinstance(Word.A, str), isinstance(Color.RED, Enum), isinstance(Color.RED, int))

type def Written[X]:
    return (str(Color.RED), f"{Color.RED}", str(Word.A))

type def Own[X]:
    return str(Loud.A)

type def Attribute[X]:
    # error: [missing-attribute]
    return Level.LOW.literal

def k(a: Instances[int], b: Written[int]):
    reveal_type(a)  # revealed: (True, True, True, False)
    reveal_type(b)  # revealed: ("Color.RED", "Color.RED", "Word.A")

# error: [invalid-type-form] "`Loud.A` has a `__str__` of its own, which a type def cannot run"
def l(a: Own[int]): ...

# error: [invalid-type-form] "`Level.LOW` is a member of an enum here, and has no `literal`. write `TypeInfo.of(Level.LOW).literal`"
def m(a: Attribute[int]): ...
```

an enum with a single member is that member.

```by
from enum import Enum

class One(Enum):
    ONLY = 1

type def Single[X]:
    return (X == One.ONLY, X in {One.ONLY}, One in {One.ONLY})

def n(a: Single[One]):
    reveal_type(a)  # revealed: (True, True, True)
```

an operator the enum has of its own would run code of the module.

```by
type def Ordered[X]:
    return Level.LOW <= 3

type def Both[X]:
    return Permission.READ | Permission.WRITE

# error: [invalid-type-form] "`Level.LOW` has a `__le__` of its own, which a type def cannot run. use its `value`"
def g(a: Ordered[int]): ...

# error: [invalid-type-form] "`Permission.READ` has a `__or__` of its own, which a type def cannot run. use its `value`"
def h(a: Both[int]): ...
```

one it has not for the operand is the operator between types.

```by
type def Optional[X]:
    return (Level.LOW | None, None | Permission.READ, Level.LOW & int, Level.LOW <= int)

def o(a: Optional[int]):
    reveal_type(a)  # revealed: (Level.LOW | None, None | Permission.READ, Level.LOW, True)
```

## `TypeInfo.of` asks about any type

an argument is a `TypeInfo`. `TypeInfo.of` gives the one of anything else that names a type.

```by
from _basedpython_extensions import TypeInfo

class Base:
    name: str = ""

class Box[T]: ...

type def Asked[X]:
    return (
        TypeInfo.of(Base).members["name"],
        TypeInfo.of(int).name,
        TypeInfo.of(int | None).union_members,
        TypeInfo.of(1).literal,
        TypeInfo.of(X) === X,
        X <= TypeInfo.of(Box),
    )

type def NoType[X]:
    return TypeInfo.of({1})

def f(a: Asked[Box[int]]):
    reveal_type(a)  # revealed: (str, "int", (int, None), 1, True, True)

# error: [invalid-type-form] "TypeError: {1} is not a type"
def g(a: NoType[int]): ...
```

a function of the module can be annotated with it, and can ask whether it was given one.

```by
from _basedpython_extensions import TypeInfo

def name_of(t: TypeInfo[int] | TypeInfo | type) -> str | None:
    return t.name if isinstance(t, TypeInfo) else t.__name__

type def Name[X]:
    return (name_of(X), name_of(int), isinstance(X, TypeInfo), isinstance(Base, TypeInfo))

def h(a: Name[str]):
    reveal_type(a)  # revealed: ("str", "int", True, False)
```

## `TypeInfo` can be imported in the body, or for the checker alone

```by
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from _basedpython_extensions import TypeInfo as Info

type def Local[X]:
    from _basedpython_extensions import TypeInfo

    return isinstance(X, TypeInfo)

type def Checked[X]:
    return isinstance(X, Info)

def f(a: Local[int], b: Checked[int]):
    reveal_type(a)  # revealed: True
    reveal_type(b)  # revealed: True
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
    # error: [invalid-explicit-return]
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

## a call with an application that could not be evaluated keeps its overload

a body that fails says nothing about the arguments, so the overload they fit is still the one that
is called, with a result that is not known. one that turns them away leaves the call to the next.

```by
from functools import partial
from typing import overload

type def Checked[X] -> object:
    if X <= str:
        return TypeError("no strings")
    if X <= int:
        raise ValueError("author bug")
    return X

@overload
def pick[T](x: list[T]) -> Checked[T]: ...
@overload
def pick(x: object) -> bytes: ...
def pick(x: object) -> object:
    raise NotImplementedError

# error: [invalid-argument-type] "`Checked` could not be evaluated: "
reveal_type(pick([1]))  # revealed: Unknown
reveal_type(pick(["a"]))  # revealed: bytes
reveal_type(pick([1.5]))  # revealed: float

# error: [invalid-argument-type] "`Checked` could not be evaluated: "
reveal_type(partial(pick, [1])())  # revealed: Unknown
```

a bound turns arguments away as the body does.

```by
from typing import overload

type def Next[X: literal int] -> object:
    return X.literal + 1

@overload
def after[T: literal int](x: T) -> Next[T]: ...
@overload
def after(x: object) -> bytes: ...
def after(x: object) -> object:
    raise NotImplementedError

type def Twice[X] -> object:
    return Next[Next[X]]

type def Wrong[X] -> object:
    return Next[X, X]

@overload
def later[T](x: T) -> Twice[T]: ...
@overload
def later(x: object) -> bytes: ...
def later(x: object) -> object:
    return b""

@overload
def wrong[T](x: T) -> Wrong[T]: ...
@overload
def wrong(x: object) -> bytes: ...
def wrong(x: object) -> object:
    return b""

def f(x: 1 | 2):
    reveal_type(after(1))  # revealed: 2
    reveal_type(after(x))  # revealed: bytes
    # and as deep as it is applied, where how many arguments a body gives is its own mistake
    reveal_type(later(1))  # revealed: 3
    reveal_type(later("a"))  # revealed: bytes
    # error: [invalid-argument-type] "`Next` takes 1 type argument, but 2 were given"
    reveal_type(wrong(1))  # revealed: Unknown

# error: [invalid-type-form] "argument 1 to `Next` is `"a"`, which is not assignable to its bound `literal int`"
bad: Twice["a"]
```

a body that fails is an error only where its overload is the one that is called.

```by
from functools import partial
from typing import overload

type def Failing[X] -> object:
    raise ValueError("author bug")

@overload
def number(x: int) -> bytes: ...
@overload
def number[T](x: T) -> Failing[T]: ...
def number(x: object) -> object:
    return b""

reveal_type(number(1))  # revealed: bytes
reveal_type(partial(number, 1)())  # revealed: bytes

@overload
def longer[T](x: list[T], y: int) -> Failing[T]: ...
@overload
def longer(x: object) -> bytes: ...
def longer(x: object, y: int = 0) -> object:
    return b""

reveal_type(partial(longer, [1])())  # revealed: bytes
```

which overload a call of a `partial` selects is not known as the `partial` is made, unless one is
left or a call can add no argument.

```by
from functools import partial
from typing import overload

type def Fails[X] -> object:
    raise ValueError("author bug")

@overload
def second[T](x: list[T], y: int = 0) -> Fails[T]: ...
@overload
def second(x: object, y: str) -> bytes: ...
def second(x: object, y: object = 0) -> object:
    return b""

@overload
def rest[T](x: list[T], *y: int) -> Fails[T]: ...
@overload
def rest(x: object, *y: str) -> bytes: ...
def rest(x: object, *y: object) -> object:
    return b""

reveal_type(partial(second, [1])("a"))  # revealed: bytes
reveal_type(partial(rest, [1])("a"))  # revealed: bytes
```

```by
from functools import partial
from typing import overload

type def Broken[X] -> object:
    raise ValueError("author bug")

@overload
def one[T](x: list[T], y: int = 0) -> Broken[T]: ...
@overload
def one(x: str, y: int = 0) -> bytes: ...
def one(x: object, y: int = 0) -> object:
    return b""

# error: [invalid-argument-type] "`Broken` could not be evaluated: "
reveal_type(partial(one, [1])(1))  # revealed: Unknown
```

each member of a union is an argument of its own.

```by
@overload
def either(x: str) -> str: ...
@overload
def either[T](x: list[T]) -> Checked[T]: ...
def either(x: object) -> object:
    raise NotImplementedError

def f(x: str | list[int], y: list[int] | str):
    # error: [invalid-argument-type] "`Checked` could not be evaluated: "
    reveal_type(either(x))  # revealed: str | Unknown
    # error: [invalid-argument-type] "`Checked` could not be evaluated: "
    reveal_type(either(y))  # revealed: Unknown | str
```

a member of a union can bring back an overload that the union as a whole rules out.

```by
from typing import TypedDict, overload

type def Failed[X] -> object:
    raise ValueError("author bug")

class Short(TypedDict):
    item: list[int]

class Long(TypedDict):
    item: list[int]
    extra: int

@overload
def named[T](*, item: list[T]) -> Failed[T]: ...
@overload
def named(*, item: object, extra: int) -> bytes: ...
@overload
def named(*, item: object, extra: int, more: int = 1) -> str: ...
def named(**arguments: object) -> object:
    return b""

def f(x: Short | Long, y: Long | Short):
    # error: [invalid-argument-type] "`Failed` could not be evaluated: "
    reveal_type(named(**x))  # revealed: Unknown | bytes
    # error: [invalid-argument-type] "`Failed` could not be evaluated: "
    reveal_type(named(**y))  # revealed: bytes | Unknown
```

what is in the brackets of a subscript is an argument as well, and is not what is wrong.

```by
from typing import overload

type def Unknowable[X] -> object:
    raise ValueError("author bug")

class Single:
    def __getitem__[T](self, key: list[T]) -> Unknowable[T]:
        raise NotImplementedError

class Table:
    @overload
    def __getitem__[T](self, key: list[T]) -> Unknowable[T]: ...
    @overload
    def __getitem__(self, key: object) -> str: ...
    def __getitem__(self, key: object) -> object:
        return ""

    @overload
    def __setitem__[T](self, key: list[T], value: Unknowable[T]) -> None: ...
    @overload
    def __setitem__(self, key: object, value: object) -> None: ...
    def __setitem__(self, key: object, value: object) -> None: ...

    @overload
    def __delitem__[T](self, key: list[T]) -> Unknowable[T]: ...
    @overload
    def __delitem__(self, key: object) -> None: ...
    def __delitem__(self, key: object) -> object: ...

def f(single: Single, table: Table):
    # error: [invalid-argument-type] "`Unknowable` could not be evaluated: "
    reveal_type(single[[1]])  # revealed: Unknown
    # error: [invalid-argument-type] "`Unknowable` could not be evaluated: "
    reveal_type(table[[1]])  # revealed: Unknown
    # error: [invalid-argument-type] "`Unknowable` could not be evaluated: "
    table[[1]] = 1
    # error: [invalid-argument-type] "`Unknowable` could not be evaluated: "
    del table[[1]]

    reveal_type(table[1])  # revealed: str
    table[1] = 1
    del table[1]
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

## a type parameter is a `TypeInfo` in the body

the body is checked, and is told what each type parameter is there: a `TypeInfo` of the argument. a
`*Xs` is a tuple of them.

```by
type def One[X]:
    reveal_type(X)  # revealed: TypeInfo[X, Any]
    return X

type def Some[*Xs]:
    reveal_type(Xs)  # revealed: (*: TypeInfo[Unknown, Any])
    return Xs
```

the bound says what `literal` is. an argument with no value has `None`, which one that has to be a
literal type is not.

```by
type def Bounded[X: int]:
    reveal_type(X.literal)  # revealed: int | None
    return X

type def Next[X: literal int]:
    reveal_type(X.literal)  # revealed: int
    return X.literal + 1

type def Upper[X: literal str]:
    reveal_type(X.literal)  # revealed: str
    return X.literal.upper()
```

`X.literal` is only a value where there is one:

```by
type def Doubled[X: int]:
    # error: [unsupported-operator]
    return X.literal * 2

type def DoubledIfKnown[X: int]:
    if X.literal is None:
        return X
    return X.literal * 2  # ok
```

## a `TypeInfo` only does what one can do

```by
type def Missing[X]:
    # error: [missing-attribute] "Object of type `TypeInfo[X, Any]` has no attribute `nope`"
    return X.nope

type def Length[X]:
    # error: [invalid-argument-type]
    return len(X)

type def Added[X]:
    # error: [unsupported-operator]
    return X + 1

type def Truth[X]:
    # error: [unsupported-bool-conversion]
    if X:
        return int
    return str

type def Each[X]:
    # error: [not-iterable]
    return [x for x in X][0]
```

what only some arguments get wrong is not reported in the body, since applying it runs it and
reports what went wrong:

```by
type def Configured[Key]:
    import os

    return str if os.environ.get(Key.literal) else None  # ok

type def Rotated[*Xs]:
    head, *tail = Xs  # ok
    return tuple[(*tail, head)]

type def OnlyFirst[*Xs]:
    def first(head, rest=None):
        return head

    return first(*Xs)  # ok

def f(a: Rotated[int, str]):
    reveal_type(a)  # revealed: (str, int)
```

a type that has a name has a `str` for it:

```by
type def Handler[X]:
    return "on_" + X.name + X.module.upper() + X.qualname

def g(a: Handler[int]):
    reveal_type(a)  # revealed: "on_intBUILTINSint"
```

## a function that a body calls is checked against its argument

```by
def double(n: int) -> int:
    return n * 2

type def Wrong[X]:
    # error: [invalid-argument-type]
    return double(X)

type def Right[X: literal int]:
    return double(X.literal)  # ok

type def Local[X]:
    def first(types: (*: object)) -> object:
        return types[0]

    # error: [invalid-argument-type]
    return first(1)

type def Undefined[X]:
    # error: [unresolved-reference]
    return undefined
```

the function a body calls can say that it takes a type:

```by
from _basedpython_extensions import TypeInfo

type def Optional[X]:
    def with_none(t: TypeInfo) -> TypeInfo:
        return t | None

    # error: [invalid-argument-type]
    with_none(1)
    return with_none(X)  # ok
```

and a function outside a body can put it in the brackets of a type, as python does:

```by
from _basedpython_extensions import TypeInfo

def listed(t: TypeInfo):
    return list[t]  # ok

type def Listed[X]:
    return listed(X)

def f(a: Listed[int]):
    reveal_type(a)  # revealed: list[int]
```

## a type parameter can be assigned to

the assignment makes the name a variable of the body, as it does the parameter of a function. until
it is made, the name is the argument.

```by
type def Bare[X]:
    X &= ~None
    return X

type def Nested[X]:
    for _ in range(2):
        X = list[X]
    return X

def f(a: Bare[int | None], b: Nested[int]):
    reveal_type(a)  # revealed: int
    reveal_type(b)  # revealed: list[list[int]]

type def Shown[X]:
    X &= ~None
    reveal_type(X)  # revealed: TypeInfo[X & not None, Any]
    return X
```

## what an operator between types gives

an operator on a `TypeInfo` gives another, and so does one that python has not got for the operands,
where they name types.

```by
type def Joined[X]:
    reveal_type(X | None)  # revealed: TypeInfo[X | None, Any]
    reveal_type(int | X)  # revealed: TypeInfo[int | X, Any]
    reveal_type(X & int)  # revealed: TypeInfo[X & int, Any]
    reveal_type(~X)  # revealed: TypeInfo[not X, Any]
    reveal_type(int & str)  # revealed: TypeInfo[Never, Any]
    reveal_type(~int)  # revealed: TypeInfo[not int, Any]
    reveal_type((int, str) | None)  # revealed: TypeInfo[(int, str) | None, Any]
    return X
```

an ordering is a `bool`, whose value is not worked out:

```by
type def Ordered[X]:
    reveal_type(X <= int)  # revealed: bool
    reveal_type(bool <= int)  # revealed: bool
    reveal_type(bool <= int <= object)  # revealed: bool
    reveal_type(None <= X)  # revealed: bool
    reveal_type((int, str) >= X)  # revealed: bool
    return X
```

where python has the operator, it is python's:

```by
type def Pythons[X]:
    reveal_type(1 | 2)  # revealed: 3
    reveal_type(1 <= 2)  # revealed: True
    reveal_type(~1)  # revealed: -2
    reveal_type({1} | {2})  # revealed: set[int]
    return X
```

two plain values are not made into types, and a value that names none is not either:

```by
type def Plain[X]:
    # error: [unsupported-operator]
    "a" | None
    # error: [unsupported-operator]
    None <= 3
    # error: [unsupported-operator]
    {1} & int
    # error: [unsupported-operator]
    ~[1]
    # error: [unsupported-operator]
    int <= [1]
    # error: [unsupported-operator]
    X | {1}
    # error: [unsupported-operator]
    X & [1]
    # error: [unsupported-operator]
    {1} | X
    return X
```

an operand that is one of several types is each of them in turn:

```by
type def Either[X]:
    kind = int if X <= int else None
    reveal_type(kind | X)  # revealed: TypeInfo[int | X, Any] | TypeInfo[None | X, Any]
    return kind | X
```

an operand that is only known to be some type is one all the same:

```by
type def ClassOf[X] -> int | None:
    kind = type(X.literal)
    return kind | None  # ok

type def Pair[X]:
    return (X.args[0], int) | None

type def Arguments[X]:
    return X.args | None

type def Below[X]:
    return ~(X.args[0], int) if (X.args[0], int) <= tuple else None

type def Folded[X]:
    result = None
    for argument in X.args:
        result = result | (argument, str)
    result |= (X.args[0], bytes)
    return result

def f(a: ClassOf[1], b: Pair[list[str]], c: Arguments[list[str]], d: Below[list[str]], e: Folded[list[str]]):
    reveal_type(a)  # revealed: int | None
    reveal_type(b)  # revealed: (str, int) | None
    reveal_type(c)  # revealed: (str,) | None
    reveal_type(d)  # revealed: not (str, int)
    reveal_type(e)  # revealed: None | (str, str) | (str, bytes)
```

outside a `type def`, an operator between classes stays python's:

```by
def outside():
    # error: [unsupported-operator]
    int & str
    # error: [unsupported-operator]
    bool <= int
```

## what is in the brackets is a value

an annotation in a body is a type expression, but `list[t]` in an expression is given what `t`
holds.

```by
type def Picked[X: literal str]:
    kinds = {"int": int, "str": str}
    return list[kinds[X.literal]]

type def Parts[X]:
    return tuple[X.args]

type def Sum[X]:
    return list[1 | 2]

type def Shown[X]:
    reveal_type(list[1 | 2])  # revealed: <class 'list[3]'>
    reveal_type(list[X])  # revealed: <class 'list[X]'>
    reveal_type(dict[str, X | None])  # revealed: <class 'dict[str, X | None]'>
    reveal_type(tuple[int, ...])  # revealed: <class '(*: int)'>
    return X

def f(a: Picked["int"], b: Parts[dict[str, int]], c: Sum[int]):
    reveal_type(a)  # revealed: list[int]
    reveal_type(b)  # revealed: (str, int)
    reveal_type(c)  # revealed: list[3]
```

so are the parts of a named tuple and of a callable:

```by
type def Row[X]:
    return (id: int, value: X.args[0])

type def Getter[X]:
    return (X) -> X.args[0]

def g(a: Row[list[str]], b: Getter[list[str]]):
    reveal_type(a)  # revealed: (id: int, value: str)
    reveal_type(b)  # revealed: (list[str]) -> str
```

and the fields of one that the body works out:

```by
from typing import NamedTuple, TypedDict

type def Fields[X]:
    return NamedTuple("Fields", [(f"field{i}", t) for i, t in enumerate(X.args)])

def h(a: Fields[dict[str, int]]):
    reveal_type(a.field0)  # revealed: str
```

what a field is given may be worked out by a function, which gives back a value too:

```by
def itself(t):
    return t

type def Inner[X]:
    def replaced(t):
        return list[replaced(t.args[0])] if t <= list else t | None

    return NamedTuple("Inner", [("a", list[itself(X)]), ("b", replaced(X)), ("c", X & ~None)])

def i(a: Inner[list[int]]):
    reveal_type(a.a)  # revealed: list[list[int]]
    reveal_type(a.b)  # revealed: list[int | None]
    reveal_type(a.c)  # revealed: list[int]
```

## a type def in the body of another

the body of the other is not asked what it returns, and nothing is applied while a body is checked.

```by
type def Declared[X] -> int:
    return int

type def Undeclared[X]:
    return str

type def Applies[X]:
    reveal_type(Declared)  # revealed: TypeFunction[int]
    reveal_type(Declared[X])  # revealed: TypeInfo[int, Any]
    reveal_type(Undeclared[X])  # revealed: TypeInfo[Any, Any]
    # error: [not-iterable]
    for _ in Declared:
        pass
    return Declared[X]

type def Unwrapped[X]:
    if X <= list:
        return Unwrapped[X.args[0]]
    return X
```

## what a body returns names a type

`return int` returns a class, and the application is the type the class names. a value that names no
type is reported where it is returned, whether or not the `type def` has a `->`.

```by
type def Names[X]:
    if X == int:
        return X  # ok
    if X == str:
        return list[X]  # ok
    if X == bytes:
        return 1  # ok
    return None  # ok

type def Set[X]:
    # error: [invalid-explicit-return] "A `type def` returns a type: `set[TypeInfo[X, Any]]` is not a type"
    return {X}

type def Generates[X]:  # error: [invalid-explicit-return] "`GeneratorType[Unknown, Unknown, Unknown]` is not a type"
    yield X

type def OneOf[X]:
    # error: [invalid-explicit-return] "A `type def` returns a type: `list[str]` is not a type"
    return X.name.split(".") if X.name is not None else None

type def ListIn[X]:
    # error: [invalid-explicit-return]
    return (int, [X])
```

a function in the body returns to the body, so what it returns need not name a type:

```by
type def Helped[X]:
    def names() -> list[str]:
        return list(X.members)

    return str if names() else None
```

a `TypeError` turns the arguments away, and is no result:

```by
type def Integer[X] -> int:
    if X <= int:
        return X  # ok
    return TypeError("not an integer")  # ok

type def Raised[X]:
    # error: [invalid-explicit-return] "A `type def` returns a type: `final ValueError` is not a type"
    return ValueError("not an integer")
```

## what a body returns is checked against `->`

the type that the value names has to be assignable to the declared one.

```by
type def Wrong[X] -> int:
    # error: [invalid-explicit-return] "Return type does not match returned value: expected `int`, found `str`"
    return str

type def Right[X] -> int | str:
    if X <= int:
        return bool  # ok
    if X <= str:
        return "a"  # ok
    return str if X <= bytes else int  # ok

type def OneIsWrong[X] -> int | str:
    # error: [invalid-explicit-return] "expected `int | str`, found `bytes`"
    return int if X <= int else bytes

type def Operators[X] -> int | None:
    if X <= int:
        return bool | None  # ok
    # error: [invalid-explicit-return] "expected `int | None`, found `str | None`"
    return str | None
```

nothing is known of an argument in the body, so it may be what is declared:

```by
type def Same[X] -> int:
    return X

type def Without[X] -> int:
    return X & ~None

type def Listed[X] -> list[int]:
    return list[X]

type def Part[X] -> int:
    return X.args[0]

type def Itself[X] -> X:
    return int

type def Packed[*Xs] -> (int, str):
    return Xs

type def WithNone[X] -> int:
    # error: [invalid-explicit-return] "expected `int`, found `X | None`"
    return X | None

type def MadeByItsMetaclass[X] -> int:
    class Meta(type):
        def __new__(cls, name, bases, namespace):
            return int

    class Made(metaclass=Meta): ...

    return Made  # ok
```

a named tuple is its fields, whichever way the body makes it:

```by
from typing import NamedTuple

type def Row[X] -> (id: int, value: X):
    return (id: int, value: X)

type def Called[X] -> (id: int, value: str):
    return NamedTuple("Called", [("id", int), ("value", X)])

type def Written[X] -> (id: int, value: str):
    class Written(NamedTuple):
        id: int
        value: X

    return Written

type def WrongField[X] -> (id: int, value: str):
    # error: [invalid-explicit-return] "expected `(id: int, value: str)`, found `(id: str, value: X)`"
    return NamedTuple("WrongField", [("id", str), ("value", X)])

def rows(a: Row[bytes], b: Called[str], c: Written[str]):
    reveal_type(a)  # revealed: (id: int, value: bytes)
    reveal_type(b)  # revealed: (id: int, value: str)
    reveal_type(c)  # revealed: (id: int, value: str)
```

a value that is only known to be an `int` names one of the literal types, which is wrong only where
none of them would do:

```by
type def Next[X: literal int] -> 5 | 6:
    return X.literal + 1

type def Text[X: literal int] -> str:
    # error: [invalid-explicit-return] "expected `str`, found `int`"
    return X.literal + 1
```

falling off the end returns `None`:

```by
# error: [invalid-implicit-return]
type def Sometimes[X] -> int:
    if X <= int:
        return int

# error: [invalid-implicit-return]
type def Never[X] -> int:
    pass

type def NoneIsDeclared[X] -> int | None:  # ok
    if X <= int:
        return int

type def Undeclared[X]:  # ok
    if X <= int:
        return int
```

the value is not converted, and is not read as the declared type would have it:

```by
type def Sum[X] -> 3:
    return 1 | 2  # ok

type def Flag[X] -> int:
    return True  # ok
```

an application is still checked against what is declared, with the arguments it is given:

```by
def f(
    a: Same[bool],
    # error: [invalid-type-form] "it returned `str`, which is not assignable to its declared return type `int`"
    b: Same[str],
):
    reveal_type(a)  # revealed: bool
```

## a callable can be declared to be returned

a type parameter that only a declared callable mentions is still a parameter of the `type def`.

```by
type def Handler[X] -> (X) -> X:
    return (X) -> X

def f(a: Handler[int]):
    reveal_type(a)  # revealed: (int) -> int

def generic[T](t: T) -> Handler[T]:
    raise NotImplementedError

def g(text: str):
    reveal_type(generic(text))  # revealed: (str) -> str
```

## a declared return type can apply another type def

what is declared is then known where the arguments are.

```by
type def Element[X]:
    return X.args[0]

type def First[X] -> Element[X]:
    return X.args[0]  # ok

type alias_of[T] = Element[T]

type def Aliased[X] -> alias_of[X]:
    return alias_of[X]  # ok

type def Applies[X]:
    return First[X]

type def Shown[X]:
    reveal_type(First[X])  # revealed: TypeInfo[Any, Any]
    return X

def f(a: First[list[int]], b: Aliased[list[str]], c: Applies[list[bytes]]):
    reveal_type(a)  # revealed: int
    reveal_type(b)  # revealed: str
    reveal_type(c)  # revealed: bytes
```

a type def that is declared to return itself is not known until it is applied:

```by
type def Nested[X] -> list[Nested[X]]:
    return list[X]

type def Left[X] -> list[Right[X]]:
    return list[X]

type def Right[X] -> list[Left[X]]:
    return list[X]

type def Uses[X]:
    reveal_type(Nested[X])  # revealed: TypeInfo[Any, Any]
    return Left[X]
```

## an argument is looked up by the type it is

`X in {int, str}` asks whether `X` equals one of the types, and a `TypeInfo` says itself what it
equals.

```by
type def Known[X]:
    names = {int: "int", str: "str"}
    if X in {int, str}:
        return names[X]
    return names.get(X, "other")

def f(a: Known[int], b: Known[bytes]):
    reveal_type(a)  # revealed: "int"
    reveal_type(b)  # revealed: "other"
```

a class is looked up among arguments the same way:

```by
class Base: ...

type def HasInt[*Xs]:
    return int in Xs

type def IsBase[X]:
    return Base in X.mro

type def Position[*Xs]:
    positions = {x: i for i, x in enumerate(Xs)}
    first = positions.pop(str)
    return (first, positions[int], positions.get(bytes, "none"), [*Xs].index(int))

def g(a: HasInt[str, int], b: IsBase[Base], c: Position[str, int]):
    reveal_type(a)  # revealed: True
    reveal_type(b)  # revealed: True
    reveal_type(c)  # revealed: (0, 1, "none", 1)
```

## a collection of types

a list, a set or a dict a body makes holds arguments beside classes and the types of an operator.

```by
type def Collected[X]:
    found = [int]
    found.append(X)
    found.append(X | None)
    return tuple[tuple(found)]

type def Looked[X]:
    kinds = {"a": int}
    kinds["b"] = X
    kinds.update({"c": X.args[0]})
    return kinds["b"]

type def Seen[X]:
    seen = {int}
    seen.add(X)
    return X in seen

def f(a: Collected[str], b: Looked[list[int]], c: Seen[str]):
    reveal_type(a)  # revealed: (int, str, str | None)
    reveal_type(b)  # revealed: list[int]
    reveal_type(c)  # revealed: True
```

whichever way it is made and added to:

```by
type def Added[*Xs]:
    out = [int]
    out += Xs
    out.append(bytes)
    return tuple[tuple(out)]

type def Merged[X]:
    fields = {"id": int}
    fields |= {"value": X}
    fields["other"] = list[X]
    return tuple[tuple(fields.values())]

type def FromComprehension[X]:
    found = [t for t in (int, str)]
    found.append(X)
    fields = {str(n): t for n, t in enumerate(found)}
    fields["extra"] = bytes
    kinds = {t for t in (int, str)}
    kinds.add(X)
    return tuple[tuple(fields.values())]

type def FromConstructor[*Xs]:
    out = list(Xs)
    out += [int]
    pairs = [("a", int)]
    pairs += [("b", Xs[0])]
    return tuple[(*out, *(t for _, t in pairs))]

def g(a: Added[str], b: Merged[str], c: FromComprehension[bool], d: FromConstructor[str]):
    reveal_type(a)  # revealed: (int, str, bytes)
    reveal_type(b)  # revealed: (int, str, list[str])
    reveal_type(c)  # revealed: (int, str, bool, bytes)
    reveal_type(d)  # revealed: (str, int, int, str)
```

an empty one inside another takes a type too:

```by
type def Grouped[*Xs]:
    groups = {}
    for x in Xs:
        groups.setdefault(x.name, []).append(x)
    lists = {"a": []}
    lists["a"].append(Xs[0])
    return tuple[(*groups["int"], *lists["a"])]

def h(a: Grouped[int, str]):
    reveal_type(a)  # revealed: (int, int)
```

what is in it is still checked, and a collection of other values is an ordinary one:

```by
type def Checked[X]:
    found = [X]
    # error: [missing-union-attribute]
    found[0].nope
    counts = {"a": 1}
    counts |= {"b": 2}
    # error: [invalid-argument-type]
    counts[b"a"]
    return X
```

## what is looked up in a table of types is one of them

without a `->`, an application whose arguments are not known yet is one of the types that the body
can be seen to return.

```by
KINDS = {"integer": int, "string": str}

type def Kind[X]:
    return KINDS[X.literal]

type def KindOrBytes[X]:
    return KINDS.get(X.literal, bytes)

type def OptionalKind[X]:
    return KINDS[X.literal] | None

type def Later[X]:
    kinds = {"a": int}
    kinds["b"] = str
    return kinds[X.literal]

def f[T](a: Kind[T], b: KindOrBytes[T], c: OptionalKind[T], d: Later[T]):
    reveal_type(a)  # revealed: int | str
    reveal_type(b)  # revealed: int | str | bytes
    reveal_type(c)  # revealed: int | None | str
    reveal_type(d)  # revealed: int | str
    # error: [missing-attribute]
    a.nope
```

## what only some of the types in a table allow

which type a body looks up is known where it is applied, so a subscript that one of them allows, or
an operator between two of them, is not reported in the body.

```by
from functools import reduce
from operator import or_

KINDS = {"int": int, "list": list}

type def Of[Name, X]:
    return KINDS[Name.literal][X]

type def Any_[X]:
    return reduce(or_, [X, None])

def f(a: Of["list", int], b: Any_[int]):
    reveal_type(a)  # revealed: list[int]
    reveal_type(b)  # revealed: int | None

# error: [invalid-type-form]
def g(a: Of["int", int]): ...

type def Neither[X]:
    kinds = {"int": int, "str": str}
    # error: [not-subscriptable]
    # error: [not-subscriptable]
    return kinds[X.literal][X]
```

## a recursive type alias in a union

```by
type Json = int | list[Json]
type Nested[T] = (T, Nested[list[T]] | None)

type def OptionalJson[X]:
    return Json | None

type def OptionalNested[X]:
    return Nested[X] | None

type def InSet[X]:
    return X in {int, str}

def f(a: OptionalJson[int], b: OptionalNested[int]):
    reveal_type(a)  # revealed: int | list[Json] | None
    reveal_type(b)  # revealed: (int, Nested[list[int]] | None) | None

# error: [invalid-type-form] "cannot be looked up in a set or a dict"
def g(a: InSet[Json]): ...
```
