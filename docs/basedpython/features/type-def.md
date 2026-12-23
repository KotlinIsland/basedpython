# `type def` type functions

a `type def` is a function that takes types and returns a type. it is applied with `[]`, and its body is
run by the type checker:

```by
type def Element[X]:
    if X <= list:
        return X.args[0]
    return X

def f(a: Element[list[int]], b: Element[str]):
    reveal_type(a)  # int
    reveal_type(b)  # str
```

the body can do anything that python can, such as reading a file:

```by
import json
from pathlib import Path
from typing import NamedTuple

KINDS = {"integer": int, "string": str, "number": float, "boolean": bool}

type def Row[Schema]:
    fields = json.loads(Path(Schema.literal).read_text())
    return NamedTuple("Row", [(name, KINDS[kind]) for name, kind in fields.items()])

def parse(line: str) -> Row["row.schema.json"]:
    raise NotImplementedError

def use():
    row = parse("1,a,2.0")
    reveal_type(row.name)   # str
    reveal_type(row.score)  # float
```

where `row.schema.json` contains:

```json
{ "id": "integer", "name": "string", "score": "number" }
```

to choose between types by pattern, use a [match type](match-types.md)

## the body

the parameters are the type arguments. these operators can be used on types:

| written                    | means                                              |
| -------------------------- | -------------------------------------------------- |
| `X <= int`                 | `X` is a subtype of `int`                          |
| `X == int`                 | the types are the same                             |
| `X in {int, str}`          | `X` is one of these types                          |
| `X \| None`, `X & Y`, `~X` | the union, the intersection, everything except `X` |
| `list[X]`                  | a generic class with the argument `X`              |

the operators work on any types, so `int & str` and `~int` are types, and `int <= object` is `True`:

- between two values that are not types, the operator is the usual one: `1 | 2` is `3`, and `None <= 3` is an
    error
- `(A, B) <= (C, D)` compares two tuples item by item. use `tuple[A, B] <= tuple[C, D]` to compare the types
- a type is neither true nor false, so `if X:` and `X or int` are errors

and a type parameter has these attributes:

| written                 | is                                                    |
| ----------------------- | ----------------------------------------------------- |
| `X.name`                | the name of its class, such as `"list"`               |
| `X.literal`             | the value of a literal type, otherwise `None`         |
| `X.args`                | the type arguments, `(str, int)` for `dict[str, int]` |
| `X.union_members`       | the members of a union, otherwise `None`              |
| `X.members`             | a mapping from the names of its attributes to types   |
| `X.mro`                 | the classes it inherits from, starting with itself    |
| `X.kind`                | `"class"`, `"literal"`, `"union"`, `"callable"`, ...  |
| `X.is_assignable_to(Y)` | whether an `X` is accepted where a `Y` is expected    |
| `X.is_disjoint_from(Y)` | whether no value is both                              |

`(X) -> None` has the `args` `([X], None)`. the parameters of `(...) -> None` are `...`, and the
unchecked ones of `Callable[dynamic, None]` are `dynamic`, so `Callable[parameters, returned]` makes each
of them again

`<=` works as in the type checker: `bool <= int` is true, `float <= int` is false, and a class is a subtype
of a protocol that it matches:

```by
from typing import Protocol

class HasName(Protocol):
    name: str

class Person:
    name: str = ""

type def Label[X]:
    if X <= HasName:
        return X.members["name"]
    return None

def f(a: Label[Person], b: Label[int]):
    reveal_type(a)  # str
    reveal_type(b)  # None
```

`X in {int, str}` with a set or the keys of a dict only works for a class, a union of classes or a literal
type. it is an error for any other type, and for a type alias that refers to itself, such as
`type Json = int | list[Json]`. `X in (A, B)` with a tuple works for any type

a literal type has its value in `X.literal`:

```by
type def Camel[Name]:
    head, *rest = Name.literal.split("_")
    return head + "".join(word.capitalize() for word in rest)

def f(n: Camel["user_id"]):
    reveal_type(n)  # "userId"
```

### `TypeInfo`

a type parameter is a `TypeInfo` in the body. a function that the body calls can use it as an annotation:

```by
from basedpython_extensions import TypeInfo

class Base:
    name: str = ""

def names(t: TypeInfo) -> list[str]:
    return [name for name in t.members if not name.startswith("_")]

type def First[X]:
    return names(X)[0]

type def FirstOfBase[X]:
    return names(TypeInfo.of(Base))[0]

def f(a: First[Base], b: FirstOfBase[int]):
    reveal_type(a)  # "name"
    reveal_type(b)  # "name"
```

a class that is written in the body, such as `int` or `Base`, is an ordinary class there and does not have the
attributes of a `TypeInfo`. `TypeInfo.of(Base)` gives its `TypeInfo`

`TypeInfo` is imported from [`basedpython_extensions`](basedpython-extensions.md), which has to be installed

### errors in the body

the body is type checked like any other function, so a mistake is an error where it is written, even if the
type function is never applied:

```by
type def Wrong[X]:
    if X:             # error: a type is neither true nor false
        return X.nope # error: a `TypeInfo` has no `nope`
    return X + 1      # error: `+` is not supported
```

the returned value has to be a type, and has to match the declared return type:

```by
type def Count[X] -> int:
    if X <= list:
        return {X}  # error: a set is not a type
    if X <= str:
        return str  # error: expected `int`, found `str`
    return X        # ok: `X` may be an `int`
```

some mistakes are only reported where the type function is applied:

- using a class of the module in a way that [the body cannot](#using-names-from-the-module), such as `User()`
- a value that is not a type inside brackets or a field, as in `list[{1}]` and `(id: [int])`
- a mistake that only some arguments cause, such as `head, *rest = Xs` when there are no arguments
- a mistake that only some of the types in a dict cause, such as `kinds[name][X]` for
    `kinds = {"int": int, "list": list}`
- a mistake with a class, function or value of another module whose definition applies a type function

### the returned type

the returned value is read as a type, so `return 1` is the type `1`:

```by
type def Version[X]:
    return 1

type def Entry[X]:
    return (str, X?)

type def Handler[X]:
    return (X) -> None

def f(a: Version[int], b: Entry[int], c: Handler[int]):
    reveal_type(a)  # 1
    reveal_type(b)  # (str, int | None)
    reveal_type(c)  # (int) -> None
```

- an operator between two values is the usual operator, so `return 1 | 2` is `3`. use `Literal[1, 2]` for
    the union
- `(id: int, value: X)`, `NamedTuple(...)` and `namedtuple(...)` give a
    [named tuple](anonymous-named-tuple.md)
- any other class created in the body, including an [inline protocol](inline-protocol.md), is an error. so is
    a callable with a type parameter, a receiver or a `raises` clause

to reject an argument, return a `TypeError`. the message is reported where the type function is applied:

```by
type def Hashed[X]:
    if X <= list:
        return TypeError("a list is not hashable")
    return X

def f(a: Hashed[list[int]]): ...  # error: a list is not hashable
```

### using names from the module

the body can use the classes, type aliases, imports, constants and functions of its module, and other type
functions. it can apply itself:

```by
type def Innermost[X]:
    if X <= list:
        return Innermost[X.args[0]]
    return X

def f(a: Innermost[list[list[int]]]):
    reveal_type(a)  # int
```

the module itself is not run, only the assignments to the names that the body uses:

- a statement that changes a value without assigning it, such as `KINDS.update(...)`, has no effect
- a class of the module cannot be instantiated or inherited from, and only its nested classes, enum members and
    type functions can be read
- an enum member has a `name` and a `value`, but the operators of its enum cannot be used
- a class or a type function from another module of the project can be used, but not a value
- every application starts fresh. a global that one application changes is not changed for the next

### errors and the environment

when the body raises an exception, it is reported where the type function is applied, along with the traceback:

```by
def g(row: Row["missing.json"]): ...  # error: `Row` could not be evaluated: FileNotFoundError
```

- a relative path is relative to the directory that the type checker was started in
- the result can depend on the machine, for example when the body reads an environment variable. to get the
    same types everywhere, only read files that are in the repository

## type parameters

a type parameter can have a bound and a default. `*Xs` accepts any number of types, and is a tuple in the body:

```by
type def Pair[X: int, Y = str]:
    return (X, Y)

type def Last[*Xs]:
    return Xs[-1]

def f(a: Pair[bool], b: Last[int, str, bytes]):
    reveal_type(a)  # (bool, str)
    reveal_type(b)  # bytes

def g(a: Pair[bytes]): ...  # error: `bytes` is not assignable to the bound `int`
```

the bound `literal int` only accepts one literal value, so `int` and `1 | 2` are errors:

```by
type def Next[X: literal int]:
    return X.literal + 1

def f(a: Next[4]):
    reveal_type(a)  # 5

def g(a: Next[int]): ...  # error: `int` is not assignable to the bound `literal int`
```

## where it can be used

a type function can be applied wherever a type can be written:

```by
type def Opt[X]:
    return X | None

x: Opt[int]  # int | None

class Holder:
    y: Opt[str]  # str | None

def f(xs: list[Opt[int]]): ...

type Alias = Opt[int]
```

it cannot be used as a value, because it does not exist at runtime:

```by
def g():
    print(Opt)    # error: it can only be applied in a type expression
    t = Opt[int]  # error: it can only be applied in a type expression
```

## in generic code

an application to a type parameter is evaluated when the type parameter is known. until then it has the declared
return type of the type function:

```by
type def F[X] -> int | str:
    if X <= int:
        return int
    return str

def generic[T](x: T) -> F[T]:
    raise NotImplementedError

def unreduced[T](x: F[T]):
    reveal_type(x)  # int | str

def specialized():
    reveal_type(generic(True))  # int
    reveal_type(generic(1.5))   # str
```

this works for the type parameters of a class too

- a result that does not match the declared return type is an error
- without a declared return type, the types that the body returns are used, or `Unknown` when they cannot be
    determined

when a call solves a type parameter to a type that the type function rejects, the call is an error:

```by
def dedupe[T](xs: list[T]) -> set[Hashed[T]]:
    raise NotImplementedError

dedupe([[1], [1]])  # error: a list is not hashable
```

an application that a call solves has no result where it is rejected or cannot be evaluated, and is `Unknown`. not
every one of them is reported. these are some that are `Unknown` without an error:

- a type parameter of a class (`Box(1).get()`)
- a type alias (`A[int]`)
- type arguments that are written out (`f[int](1)`)
- a call of a `partial` that is given the argument the type parameter is solved from (`partial(f)(1)`). where the
    `partial` has it already (`partial(f, 1)()`), it is reported
- a call of a value that is typed as a callable, such as a parameter or an attribute `cb: [T](T) -> Hashed[T]`
- a function that is called through a `ParamSpec`, as in `asyncio.to_thread(f, 1)`
- a call whose argument is a union that leaves a type parameter unsolved, such as `list[int] | list[str]` for a
    `list[T]`

in some places an application is `Unknown` even where the type function accepts its arguments:

- a function that is passed where a callable of the form `(A) -> R` is wanted, as in `map(f, xs)`
- a function that is held by a class attribute without an annotation, as in `class A: f = f`

a call of an overloaded function uses the next overload when the type function rejects the arguments, as a bound of
its type parameters does too, but not when it cannot be evaluated, since that says nothing about them

## execution

- the body runs in the python of the project's environment, or otherwise in the `python3` on `PATH`
- when the project's environment has no interpreter in it, no type function is run. an application in an
    annotation is an error and is read as the declared return type, and a call that solves one is an error too
- an application that takes longer than 10 seconds is stopped, and is an error
- a type function from a dependency is not run
- checking the body does not run it, and does not run another type function that the body applies to get a
    value, as in `return Other[X]`
- when the environment variable `BY_NO_TYPE_FUNCTIONS` is set, no type function is run, and an application in an
    annotation is an error. a call that solves one is not reported, and is `Unknown`. the same goes for a workspace
    your editor does not trust

## transpilation

the output contains the result of each application, and the type functions are removed:

```by
type def F[X]:
    return int

def f(a: F[bool]): ...
```

transpiles to:

```python
def f(a: int): ...
```

an application to a type parameter becomes the declared return type, or `Any` when the return type is not known. a
result that cannot be written in python, such as a named tuple, also becomes `Any`

see also [symbolic operations in types](symbolic-type-ops.md) and [attribute types](attribute-types.md)
