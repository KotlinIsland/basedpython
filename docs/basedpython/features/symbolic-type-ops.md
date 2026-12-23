# symbolic operations in types

an operation on literal types can be written as a type. it is replaced by its result:

```by
type A = 1
type B = 2

c: A + B  # 3

let d = 2

e: 1 + typeof d  # 3
```

transpiles to:

```python
from typing import Final, Literal

type A = Literal[1]
type B = Literal[2]

c: Literal[3]

d: Final = 2

e: Literal[3]
```

this works for every operator except `|` and `&`, which make a [union][pep604] and an
[intersection](type-operators.md#intersections). the operands can be ints, strings, floats, complex numbers, type
aliases and [`typeof`](typeof.md):

```by
s: "foo" + "bar"  # "foobar"
n: 2 ** 8         # 256
f: 1.5 + 1.5      # 3.0
g: -3 * 2         # -6
xs: list[1 + 1]   # list[2]
u: 1 + 1 | 4      # 2 | 4
```

an operation without a known result, such as `int + str`, is an error (`invalid-type-form`)

## type parameters

an operand can be a type parameter. the result is then worked out for each use:

```by
class Array[Dim: int]

def extend[Dim: int](a: Array[Dim]) -> Array[Dim + 1]:
    ...

def f(data: Array[5]):
    reveal_type(extend(data))          # Array[6]
    reveal_type(extend(extend(data)))  # Array[7]
```

### checking the body

the body has to return the value that the operation describes:

```by
def succ[I: int](i: I) -> I + 1:
    return i + 1  # ok

def wrong[I: int](i: I) -> I + 1:
    return i  # error: expected `I + 1`, found `I`
```

for `+`, `-`, `*` and the unary operators, the body can write the same value in a different way:

```by
def rearranged[I: int](i: I) -> I * 2 + 1:
    return 1 + 2 * i

def twice[I: int](i: I) -> I + 2:
    return succ(succ(i))

def cancels[I: int](i: I) -> I:
    return i + 1 - 1
```

for a method call, the body has to make the same call:

```by
def starts[S: str](s: S) -> S.startswith("foo"):
    return s.startswith("foo")  # ok

def wrong[S: str](s: S) -> S.startswith("foo"):
    return True  # error: expected `S.startswith("foo")`, found `True`
```

for a comparison or an [attribute type](attribute-types.md), only the general type is checked. any
`bool` is accepted for `I < 3`

use a [`cast!`](cast.md#cast-raise-on-a-mismatch) when the type checker cannot prove that the value is right:

```by
def from_len[I: int](i: I, xs: list[int]) -> I + 1:
    return len(xs) cast! I + 1
```

### in a list

a new list without an expected type has the general type of its elements, as it does for a literal:

```by
def plus[I: int](i: I, x: I + 1):
    reveal_type([i + 1])  # list[int]
    reveal_type([x])      # list[I + 1], because `x` is annotated

def exact[I: int](i: I) -> list[I + 1]:
    return [i + 1]  # ok
```

## call types

a call written as a type is the type that the call returns. the arguments are types too:

```by
def apply[A, Fn: (A) -> object](fn: Fn, a: A) -> Fn(A):
    return fn(a)

def length(s: str) -> int:
    return len(s)

reveal_type(apply(length, "abc"))  # int
reveal_type(apply(len, "abc"))     # 3
```

the call has to be allowed by the bound of the type parameter:

```by
def pair[A, Fn: (A) -> object](fn: Fn, a: A) -> Fn(A, A):  # error: too many positional arguments
    return fn(a, a)  # error: too many positional arguments
```

a returned callable can have a call type as its return type. with `B: Y`, the argument is checked
against the second parameter of the function that was passed in:

```by
def partial[A, Y, Fn: (A, Y) -> object, B: Y](fn: Fn, a: A) -> (b: B) -> Fn(A, B):
    return lambda b: fn(a, b)

def choose[T](x: T | None, y: T) -> T | None:
    return x if x is not None else y

def concat(a: int, b: str) -> bytes:
    return b""

reveal_type(partial(concat, 1)("x"))   # bytes
reveal_type(partial(choose, None)(2))  # 2 | None
partial(concat, 1)(b"x")               # error: `b"x"` is not a `str`
```

the arguments are written as they are in a call. `Fn(A, key=B)` passes a `B` by name, and
`Fn(A, *Bs)` passes the types of a pack:

```by
def apply[A, B, Fn: (A, *, key: B) -> object](fn: Fn, a: A, b: B) -> Fn(A, key=B):
    return fn(a, key=b)

def describe(a: int, *, key: str) -> bytes:
    return b""

reveal_type(apply(describe, 1, "x"))  # bytes
```

`Fn(A, **P)` passes every parameter of `P`, including the ones that have a default. this gives a
`partial` that takes the rest of the parameters of any function:

```by
def partial[A, P: (*: *, **: *), Fn: (A, **P) -> object](fn: Fn, a: A) -> (**P) -> Fn(A, **P):
    def inner(*args: *P, **kwargs: **P) -> Fn(A, **P):
        return fn(a, *args, **kwargs)
    return inner

def concat(a: int, b: str, *, c: bytes = b"") -> bytes:
    return c

def pair[X, Y](x: X, y: Y) -> (X, Y):
    return (x, y)

reveal_type(partial(concat, 1)("x", c=b"y"))  # bytes
partial(concat, 1)(2)                         # error: `2` is not a `str`
reveal_type(partial(pair, 1)("x"))            # (1, "x")
```

use `**P` rather than `*Bs` when the rest of the parameters come from the function. `*Bs` holds only
types, so a default is lost, and so are the type parameters of a generic function

to call a function rather than a type parameter, use `typeof`: `(typeof length)(str)` is `int`

## transpilation

the output contains the result of the operation. an operation on a type parameter is written as its
general type, so `-> I + 1` becomes `-> int`, and `-> Fn(A)` above becomes `-> object`

for a target before python 3.12, a result that contains a quote cannot always be written in an
f-string. this is a syntax error:

```by
type Word = "it's"

def quoted() -> str:
    return f"{list[Word + 'x']()}"  # error on python 3.11: `it'sx` contains `'`
```

[pep604]: https://peps.python.org/pep-0604/
