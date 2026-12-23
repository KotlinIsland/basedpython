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

and these attributes:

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
type. `X in (A, B)` with a tuple works for any type

a literal type has its value in `X.literal`:

```by
type def Camel[Name]:
    head, *rest = Name.literal.split("_")
    return head + "".join(word.capitalize() for word in rest)

def f(n: Camel["user_id"]):
    reveal_type(n)  # "userId"
```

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
    reveal_type(c)  # (int, /) -> None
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
- a class of the module cannot be instantiated, and only its nested classes, enum members and type functions
    can be read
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

the bound `literal int` only accepts a literal type:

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

for a type parameter of a class or a type alias this is not reported, and the declared return type is used

## execution

- the body runs in the python of the project's environment, or otherwise in the `python3` on `PATH`
- an application that takes longer than 10 seconds is stopped, and is an error
- a type function from a dependency is not run
- the body is not type checked
- when the environment variable `BY_NO_TYPE_FUNCTIONS` is set, no type function is run, and each application is
    an error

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
