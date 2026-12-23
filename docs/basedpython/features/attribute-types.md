# attribute types

in a type position, `T.a` is the type of the member `a` of the type parameter `T`:

```by
frozen data class A1:
    a: int

frozen data class A2(A1):
    a: bool

class B[T: A1]:
    x: T.a

def check(b1: B[A1], b2: B[A2]):
    reveal_type(b1.x)   # int
    reveal_type(b2.x)   # bool
```

the member is looked up on the type each specialization gives `T`, so a subclass
that redeclares it gets its own type

it works with a function's type parameters too:

```by
def get[T: A1](t: T) -> T.a:
    return t.a

reveal_type(get(A1(1)))     # int
reveal_type(get(A2(True)))  # bool
```

## a specialized receiver

the type before the `.` can also be a specialized generic:

```by
class X[T: A1]:
    x: T
    y: T.a

class Z:
    p: X[A1].x      # A1
    q: X[A2].y      # bool
    r: X[A2].x.a    # bool
```

the specialization can use a type parameter:

```by
class W[T: A1]:
    w: X[T].y       # `int` for `W[A1]`, `bool` for `W[A2]`
```

## scope

a dotted name keeps its ordinary meaning unless it starts with a type parameter, so
`mod.Class` and `Outer.Inner` name those classes:

```by
class Outer:
    class Inner: ...

x: Outer.Inner      # an `Inner` instance, not the type of the member `Inner`
```

these are not attribute types either:

- `P.args` and `P.kwargs` of a parameter pack, which basedpython spells
    [`*P` and `**P`](generics.md#forwarding)
- a metadata element of `Annotated`: the second element of `Annotated[int, T.a]` is an
    ordinary expression

an attribute type may be used anywhere a type may, including inside another type or as
the value of a generic type alias:

```by
type Alias[T: A1] = T.a
```

the member may be a field, a method, a property or a nested class, and may be
inherited. a member the bound does not have is an error (`missing-attribute`):

```by
class B[T: A1]:
    x: T.nope       # error: `T` has no attribute `nope`
```

`T: (A1, A2)` bounds `T` by a tuple type, which has no `a`:

```by
class B[T: (A1, A2)]:
    x: T.a      # error: `T` has no attribute `a`
```

with a [type parameter constraint](type-constraints.md), `T.a` is looked up on the type each
specialization picks:

```by
class C1:
    a: int

class C2:
    a: str

class C[T in (C1, C2)]:
    y: T.a      # `int` for `C[C1]`, `str` for `C[C2]`

def f[T in (C1, C2)](t: T):
    reveal_type(t.a)    # int | str
```

before it is specialized, an attribute type is the member's type on the bound:

```by
def f[T: A1](b: B[T]):
    reveal_type(b.x)    # int
```

## transpilation

python has no annotation for a member type that depends on a type parameter, so the
transpiled annotation is the member's type on the bound:

```by
class B[T: A1]:
    x: T.a
    xs: list[T.a]

type Alias[T: A1] = T.a
```

transpiles to:

```python
class B[T: A1]:
    x: int
    xs: list[int]

type Alias[T: A1] = int
```

with constraints it is the union of the member's types. a member whose type python
cannot spell, such as a method, is written as `Any`. the `.by` file is still checked
against the precise type
