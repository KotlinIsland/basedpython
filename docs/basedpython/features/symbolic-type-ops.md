# symbolic operations in types

ty evaluates operations on literal types — `1 + 1` is the type `Literal[2]`.
basedpython lets the same operations appear in a type position, so an annotation
can be written as an expression and is resolved to its result type:

```by
type A = 1
type B = 2

c: A + B            # `Literal[3]`

let d = 2

e: 1 + typeof d     # `Literal[3]`
```

transpiles to:

```python
from typing import Literal

c: Literal[3]

e: Literal[3]
```

the evaluation reuses ty's value-level operator logic, so it is not limited to
plain `int`s — any operands ty understands work, including type aliases,
[`typeof`](typeof.md), strings, floats, and complex numbers:

```by
s: "foo" + "bar"    # `Literal["foobar"]`
n: 2 ** 8           # `Literal[256]`
f: 1.5 + 1.5        # `3.0`
g: -3 * 2           # `Literal[-6]`
```

## scope

every binary operator except `|` and `&` is treated as a symbolic operation;
those two keep their dedicated meanings (`|` is a [union][pep604] and `&` is an
[intersection](intersection.md)). a folded operation is an ordinary type
expression, so it composes with the other type forms:

```by
xs: list[1 + 1]     # `list[Literal[2]]`
u: 1 + 1 | 4        # `Literal[2] | Literal[4]`
```

an operation ty cannot resolve to a concrete type (for example `+` between two
classes) is left untouched and reported as an invalid type form, the same as any
other unusable annotation.

## a type parameter operand

an operand may be a type parameter, which is not known where the annotation is
written. the operation is then kept symbolic rather than collapsed to the
parameter's bound, and re-evaluated against each specialization:

```by
class Array[Dim: int]

def extend[Dim: int](a: Array[Dim]) -> Array[Dim + 1]:
    return a

def f(data: Array[5]):
    reveal_type(extend(data))       # `Array[6]`
    reveal_type(extend(extend(data)))  # `Array[7]`
```

collapsing `Dim + 1` to `int` at the definition would throw the relationship
away and infer `Array[int]` at every call site.

### the body is checked against the operation

`I + 1` names one value per specialization, so a body has to produce *that*
value — checking against the reduced form would ask only for an `int`:

```by
def succ[I: int](i: I) -> I + 1:
    return i + 1        # ok

def wrong[I: int](i: I) -> I + 1:
    return i            # error: expected `I + 1`, found `I`
```

arithmetic on values is kept symbolic for this, so `i + 1` has the type `I + 1`
rather than `int`. two expressions naming the same value need not be written the
same way: operands may be commuted, constants folded together, terms cancelled,
and calls whose own return type is symbolic composed.

```by
def commuted[I: int](i: I) -> I + 1:
    return 1 + i

def rearranged[I: int](i: I) -> I * 2 + 1:
    return 1 + 2 * i

def twice[I: int](i: I) -> I + 2:
    return succ(succ(i))
```

a bare type parameter is the expression `I`, so it takes part in the same
comparison: terms that cancel back to what was asked for agree with it, whichever
side they were written on.

```by
def cancels[I: int](i: I) -> I:
    return i + 1 - 1

def annotated[I: int](i: I) -> I + 0:
    return i
```

`+`, `-`, `*` and the unary operators are decided this way. a call is decided
too, by a simpler rule: it stands for itself, so the only body that names its
value is the one that makes the same call.

```by
def starts[S: str](s: S) -> S.startswith("foo"):
    return s.startswith("foo")      # ok

def wrong[S: str](s: S) -> S.startswith("foo"):
    return True                     # error: expected `S.startswith("foo")`, found `True`
```

a comparison and an [attribute type](attribute-types.md) have no such decision
procedure — an attribute type reads as the bound's member until it is
specialized, which is a weaker promise than naming one value — so a body
annotated with either is checked only against the type the operation reduces to.

a body that is correct for a reason the checker cannot see takes the escape hatch
every other unprovable assignment takes:

```by
def from_len[I: int](i: I, xs: list[int]) -> I + 1:
    return len(xs) cast! I + 1
```

### a new list widens its values

a list built without an expected type widens the value of a literal expression in
it, so `[1]` is a `list[int]`. it widens the value of a symbolic expression the
same way, to the type the operation reduces to, since the list could hold any
other `int` later. a type somebody wrote stays, as a declared `Literal[1]` does:

```by
def plus[I: int](i: I, x: I + 1):
    reveal_type([i + 1])    # `list[int]`
    reveal_type([x])        # `list[I + 1]`

def exact[I: int](i: I) -> list[I + 1]:
    return [i + 1]          # ok: the return type is what the list is expected to be
```

## call types

a call in a type position is the type the call returns. the callee and the
arguments are types, each standing for a value of that type, so `Fn(A)` is what
calling an `Fn` with an `A` gives:

```by
def apply[A, Fn: (A) -> object](fn: Fn, a: A) -> Fn(A):
    return fn(a)

def length(s: str) -> int:
    return len(s)

reveal_type(apply(length, "abc"))   # `int`
reveal_type(apply(len, "abc"))      # `Literal[3]`
```

while the callee is a type parameter the call is kept symbolic, and each call of
`apply` makes it again with the function it was given. the call is checked
against the parameter's bound, as `I + 1` needs `I` to support `+`, so the bound
is what says how the body may call it:

```by
def pair[A, Fn: (A) -> object](fn: Fn, a: A) -> Fn(A, A):   # error: too many positional arguments
    return fn(a, a)                                         # error: too many positional arguments
```

a returned callable makes the call when it is called, which is what a partial
application needs: the type of `b` is only known once one is passed. `B: Y`
bounds it by the second parameter of the function given, so a `partial` of
`concat` takes only a `str`

```by
def partial[A, Y, Fn: (A, Y) -> object, B: Y](fn: Fn, a: A) -> (b: B) -> Fn(A, B):
    return lambda b: fn(a, b)

def choose[T](x: T | None, y: T) -> T | None:
    return x if x is not None else y

def concat(a: int, b: str) -> bytes:
    return b""

reveal_type(partial(concat, 1)("x"))    # `bytes`
reveal_type(partial(choose, None)(2))   # `Literal[2] | None`
partial(concat, 1)(b"x")                # error: `b"x"` does not satisfy the bound `str`
```

a callee that is a function rather than a type parameter answers the call where
it is written, so `(typeof f)(int)` is the type `f` returns for an `int`

## polyfill

there is no runtime construct: the operation is resolved at transpile time and
the result type is written directly into the output. `Literal` is imported from
`typing` when a folded result needs it. an operation that is still symbolic is
written as the type it reads as before it is specialized, so `-> Fn(A)` above is
`-> object`

an operation written inside an f-string value, such as the type a `cast` names,
is written there as the type it folds to. before python 3.12 a replacement field
can hold neither a backslash nor the quote of the f-string around it, so a string
of the folded type takes the other quote, and one that neither quote can hold is
reported by `by check`:

```by
type Word = "it's"

def shown() -> str:
    return f"{list['a' + 'b']()}"        # written `Literal['ab']`
def quoted() -> str:
    return f"{list[Word + 'x']()}"       # error on a python 3.11 target: `it'sx` holds `'`
```

[pep604]: https://peps.python.org/pep-0604/
