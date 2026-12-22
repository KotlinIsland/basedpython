# `type def` type functions

a `type def` is a function from types to a type. it is applied with `[]` in a
type expression, and the application is evaluated by *executing its body* — real
python, which may do anything python can. so a type can be read off the world:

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

given `row.schema.json` on disk:

```json
{ "id": "integer", "name": "string", "score": "number" }
```

the checker opens that file, parses it, and builds the row type out of what it
found. edit the json and the type changes. there is no static description of
this anywhere — the answer exists only because the body ran.

where a [match type](match-types.md) chooses between cases by pattern, a
`type def` computes.

## the body

the parameters are the type arguments and the return value is the resulting
type. inside the body a type is a value, so the operators python already has
mean what they say:

| written                    | means                                                              |
| -------------------------- | ------------------------------------------------------------------ |
| `X <= int`                 | `X` is a subtype of `int` — the mro decides, not the numeric tower |
| `X == int`                 | the two are the same type                                          |
| `X in {int, str}`          | `X` is one of these types                                          |
| `X \| None`, `X & Y`, `~X` | the union, the intersection, everything but `X`                    |
| `list[X]`                  | a generic class applied to `X`                                     |

and it can be asked about its parts:

| written                 | is                                                    |
| ----------------------- | ----------------------------------------------------- |
| `X.name`                | the name of its class, `"list"`                       |
| `X.literal`             | the value when `X` is a literal type, else `None`     |
| `X.args`                | its type arguments: `(str, int)` for `dict[str, int]` |
| `X.union_members`       | the members when `X` is a union, else `None`          |
| `X.members`             | its attributes, a mapping from a name to a type       |
| `X.mro`                 | the classes it inherits from, itself first            |
| `X.kind`                | `"class"`, `"literal"`, `"union"`, `"callable"`, …    |
| `X.is_assignable_to(Y)` | whether an `X` is accepted where a `Y` is expected    |
| `X.is_disjoint_from(Y)` | whether nothing is both                               |

the answers are the checker's, so a protocol matches by structure and a class of
the program is told apart from another with the same name:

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

`X in (A, B)` works for any types. a set or the keys of a dict can only be looked
through for a class, a union of classes, or a type with a single value, and it is
an error to look for another type there.

`<=` is subtyping, so `bool` passes and `float` does not:

```by
type def IsInt[X]:
    if X <= int:
        return int
    return str


def f(a: IsInt[int], b: IsInt[bool], c: IsInt[str], d: IsInt[float]):
    reveal_type(a)  # int
    reveal_type(b)  # int
    reveal_type(c)  # str
    reveal_type(d)  # str
```

a literal argument carries its value, so a type function can branch on it — or
compute with it, which is what the header example does:

```by
type def Big[X]:
    if X.literal is not None and X.literal > 3:
        return str
    return int


type def Camel[Name]:
    head, *rest = Name.literal.split("_")
    return head + "".join(word.capitalize() for word in rest)


def f(n: Camel["user_id"]):
    reveal_type(n)  # "userId"
```

### what it returns

a returned value is read as it would be in a type expression. a class is its
instances, and a value is its literal type, so `return 1` is the type `1`:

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

the body is ordinary code, though, and so is what is between the brackets of a
subscript in it. `list[kinds[name]]` looks a type up, and an operator between
two values is that operator: `return 1 | 2` is `3`. for a union of literals,
write `Literal[1, 2]`.

`(id: int, value: X)`, or a `NamedTuple` or `namedtuple` made in the body, is the
type of a [named tuple](anonymous-named-tuple.md) with those fields. any other
class made there, an [inline protocol](inline-protocol.md) included, is not a
type the program has, and is an error. so is a callable with a type parameter, a
receiver or a `raises` clause.

to turn an argument away, return a `TypeError`. its message is reported where the
type function is applied:

```by
type def Hashed[X]:
    if X <= list:
        return TypeError("a list is not hashable")
    return X


def f(a: Hashed[list[int]]): ...  # error: a list is not hashable
```

### what it can name

the body can use the names of its module: classes, type aliases, imports,
constants and functions. it can apply another `type def`, or itself:

```by
type def Element[X]:
    if X <= list:
        return Element[X.args[0]]
    return X


def f(a: Element[list[list[int]]]):
    reveal_type(a)  # int
```

the module itself is not run. what the body names from it is run on its own
instead: every assignment to it, but not a statement such as `KINDS.update(...)`
that changes it without assigning it. a class of the module stands for a type
there, so it cannot be called, and of what is in it only other classes, enum
members and `type def`s can be read. a class or a `type def` from another module
of the project can be used too, but not a value from one.

each application starts afresh, so nothing one leaves behind, such as a patched
module or a global it assigned, is there for the next.

### what it can do

nothing restricts the body. it may import, read the filesystem, consult the
environment, or reach the network — the footgun belongs to the author:

```by
type def Configured[Key]:
    import os

    return str if os.environ.get(Key.literal) else None


type def Fields[Spec]:
    import json

    kinds = {"integer": int, "string": str}
    return tuple[tuple(kinds[v] for v in json.loads(Spec.literal).values())]


def f(a: Configured["HOME"], b: Fields['{"id": "integer", "name": "string"}']):
    reveal_type(a)  # str        — because `HOME` is set where the checker ran
    reveal_type(b)  # (int, str)
```

which is worth saying plainly: a type function makes checking depend on the
machine it runs on. two developers whose environment differs get two different
answers, and so do CI and a laptop. keep the inputs to one in the repository —
a checked-in schema, a vendored file — rather than in the ambient environment,
unless you mean the type to vary.

a body that fails is reported at the application, with its traceback, rather
than crashing the checker or quietly giving `Unknown`:

```by
def g(row: Row["missing.json"]):  # error: `Row` could not be evaluated:
    ...                          # FileNotFoundError: … 'missing.json'
```

a relative path is resolved by python, so it is relative to the directory the
checker was invoked from — not to the file the annotation is written in.

## type parameters

a type parameter can have a bound, which is checked before the body runs, and a
default. `*Xs` takes any number of types, and is a tuple of them in the body:

```by
type def Pair[X: int, Y = str]:
    return (X, Y)


type def Last[*Xs]:
    return Xs[-1]


def f(a: Pair[bool], b: Last[int, str, bytes]):
    reveal_type(a)  # (bool, str)
    reveal_type(b)  # bytes


def g(a: Pair[bytes]): ...  # error: argument 1 to `Pair` is `bytes`, which is not
                            # assignable to its bound `int`
```

`literal int` takes only an argument that has a value, so the body need not
consider one that has none:

```by
type def Next[X: literal int]:
    return X.literal + 1


def f(a: Next[4]):
    reveal_type(a)  # 5


def g(a: Next[int]): ...  # error: argument 1 to `Next` is `int`, which is not
                          # assignable to its bound `literal int`
```

## where an application may appear

anywhere a type may — a signature, a variable annotation, a class body, nested
inside another type:

```by
type def Opt[X]:
    return X | None


x: Opt[int]                       # int | None


class Holder:
    y: Opt[str]                   # str | None


def f(xs: list[Opt[int]]): ...


type Alias = Opt[int]
```

the name itself is not a value. a `type def` is erased when transpiling, so
naming one outside a type expression would emit python that raises `NameError`,
and it is rejected in either spelling:

```by
def f():
    print(F)        # error: it can only be applied in a type expression
    t = F[int]      # error: it can only be applied in a type expression
```

## a deferred application

an application whose arguments are all known is evaluated immediately, and
memoized. one that still mentions a type parameter cannot run — the argument is
not known yet — so it stays symbolic and behaves as the function's **declared
return type**, then re-runs once the parameter is substituted:

```by
type def F[X] -> int | str:
    if X <= int:
        return int
    return str


def generic[T](x: T) -> F[T]:
    raise NotImplementedError


def unreduced[T](x: F[T]):
    reveal_type(x)              # int | str — only the declared return is known


def specialized():
    reveal_type(generic(True))  # int
    reveal_type(generic(1.5))   # str
```

a class type parameter defers the same way a function's does:

```by
class Holder[T]:
    x: F[T]


def unreduced[T](h: Holder[T]):
    reveal_type(h.x)            # int | str


def specialized(h: Holder[bool]):
    reveal_type(h.x)            # int
```

the declared return type is what generic code is checked against, so a result
outside it is an error:

```by
type def Wrong[X] -> int:
    return str


def f(a: Wrong[bool]): ...  # error: it returned `str`, which is not assignable to
                            # its declared return type `int`
```

without one, the types the body can be seen to return are used, and `Unknown`
where they cannot be told:

```by
type def G[X]:
    return int


def unreduced[T](x: G[T]):
    reveal_type(x)  # int
```

a call is reported when the type function turns away the type it was solved to:

```by
def dedupe[T](xs: list[T]) -> set[Hashed[T]]:
    raise NotImplementedError


dedupe([[1], [1]])  # error: a list is not hashable
```

that covers the function's own type parameters. where the parameter is one of a
class or a type alias, a result that is turned away is not reported, and the
declared return type is used.

## execution

the body runs in the python of the project's environment, or in the `python3` on
`PATH` if it has none. an application that takes longer than 10 seconds is
stopped and reported. only
a **first-party** type function is executed — one from a dependency is not run —
and setting `BY_NO_TYPE_FUNCTIONS` disables execution entirely.

the body is not itself type-checked yet. see
[the design note](../development/type-def-design.md) for what that leaves open.

## lowering

a type function has no runtime meaning: every application is resolved before
anything runs, and the declaration is erased.

```by
type def F[X]:
    return int


def f(a: F[bool]): ...
```

transpiles to:

```python
def f(a: int): ...
```

an application that could not be reduced lowers to the declared return type,
the same reduced form every [symbolic operation](symbolic-type-ops.md) falls
back to. without a declared one it lowers to `Any`, and so does a result that has
no spelling in python, such as a named tuple or a callable.

## see also

- [match types](match-types.md) — choosing a type by pattern instead of by code
- [symbolic operations in types](symbolic-type-ops.md) — arithmetic and
    comparisons kept symbolic until specialization
- [attribute types](attribute-types.md) — naming a member's type on a parameter
