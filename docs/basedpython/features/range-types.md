# integer range types

the type checker tracks the bounds of an `int`. a loop over a `range(...)`, arithmetic, and
comparisons produce a `LiteralRange`:

```py
for i in range(3, 10):
    reveal_type(i)  # LiteralRange[3, 10]
    reveal_type(i + 1)  # LiteralRange[4, 11]

reveal_type(11 in range(11))  # Literal[False]
```

`LiteralRange[3, 10]` contains every int from 3 to 9. the stop is not included, as in
`range(3, 10)`

this applies to `.py` files as well as `.by` files

## writing a range

`LiteralRange` is imported from [`basedpython_extensions`](basedpython-extensions.md). it takes a
start and a stop, and `None` for no limit:

```py
from basedpython_extensions import LiteralRange

def f(
    a: LiteralRange[3, 10],  # 3 to 9
    b: LiteralRange[10, None],  # 10 and up
    c: LiteralRange[None, 0],  # every negative int
    d: LiteralRange[None, None],  # every int
): ...
```

- both arguments are int literals or `None`. a name, a `bool`, an empty range, or a third
    argument is an `invalid-type-form` error
- a literal has to fit in a signed 64-bit integer. the stop can also be `2**63`
- a range of one value is a literal: `LiteralRange[5, 6]` is `Literal[5]`

at run time `get_type_hints` reads the annotation as the range:

```py
from typing import get_type_hints

from basedpython_extensions import LiteralRange

def digit() -> LiteralRange[0, 10]:
    return 7

get_type_hints(digit)  # {'return': LiteralRange[0, 10]}
```

## assignability

a range is a subtype of `int`, and contains the int literals between its ends:

```py
from typing import Literal, SupportsIndex
from basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 10]):
    a: int = x  # ok
    b: SupportsIndex = x  # ok
    c: LiteralRange[0, 100] = x  # ok
    d: LiteralRange[0, 10] = 9  # ok

    e: LiteralRange[0, 5] = x  # error
    g: LiteralRange[0, 10] = 10  # error: the stop is not included
    h: Literal[5] = x  # error
```

`LiteralRange[0, 2]` is equivalent to `Literal[0, 1]`, and `LiteralRange[0, 10]` to
`LiteralRange[0, 5] | LiteralRange[5, 10]`

a range does not contain `True` or `False`, or an instance of a subclass of `int`. so an `int`
cannot be assigned to a range, because it could be one of those. a range can be assigned to
[`final int`](type-modifiers.md):

```by
from basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 10], b: bool, i: int):
    a: LiteralRange[0, 10] = True  # error
    c: LiteralRange[0, 10] = b  # error
    d: LiteralRange[None, None] = i  # error
    e: final int = x  # ok
```

## unions

in a union, ranges that overlap or touch are merged, and a range absorbs the literals inside it:

```py
from typing import Literal
from basedpython_extensions import LiteralRange

def f(
    a: LiteralRange[0, 5] | LiteralRange[5, 9],  # LiteralRange[0, 9]
    b: LiteralRange[0, 10] | Literal[5, 100],  # LiteralRange[0, 10] | Literal[100]
    c: Literal[0, 1],  # Literal[0, 1]
    d: LiteralRange[0, 10] | int,  # int
): ...
```

a union with more than 8192 int literals and ranges is widened to one range that spans all of them

## arithmetic

`+`, `-`, `*`, `//`, `%`, and the unary `-`, `+` and `~` give a range when the operands are ranges,
int literals or bool literals:

```py
from basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 10], b: LiteralRange[-5, 5], n: LiteralRange[0, None]):
    reveal_type(a + 1)  # LiteralRange[1, 11]
    reveal_type(a - b)  # LiteralRange[-4, 15]
    reveal_type(a * 2)  # LiteralRange[0, 19]
    reveal_type(a // 2)  # LiteralRange[0, 5]
    reveal_type(a % 3)  # LiteralRange[0, 3]
    reveal_type(-a)  # LiteralRange[-9, 1]
    reveal_type(n + 1)  # LiteralRange[1, None]
```

- the operands are treated as unrelated values, so `a - a` is `LiteralRange[-9, 10]`
- when an end of the result does not fit in 64 bits, it becomes `None`
- when the divisor may be 0, the result is `int`. when it is always 0, the operation is a
    `division-by-zero` error
- `**`, the bitwise operators and the shifts give an `int`, and `/` gives a `float`

in a `.by` file the operations also work in types, see
[symbolic operations in types](symbolic-type-ops.md):

```by
from basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 10] + 1, b: -LiteralRange[0, 10]):
    reveal_type(a)  # LiteralRange[1, 11]
    reveal_type(b)  # LiteralRange[-9, 1]
```

## comparisons

a comparison is `Literal[True]` or `Literal[False]` when the result is the same for every pair of
values, and `bool` otherwise:

```py
from basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 10], b: LiteralRange[10, 20], c: LiteralRange[5, 15]):
    reveal_type(a < 10)  # Literal[True]
    reveal_type(a > 9)  # Literal[False]
    reveal_type(a > 5)  # bool
    reveal_type(a < b)  # Literal[True]
    reveal_type(a < c)  # bool
    reveal_type(a == 20)  # Literal[False]
    reveal_type(a == 5)  # bool
```

a comparison with a value of another type, such as `int` or `float`, is a `bool`

## narrowing

`<`, `<=`, `>`, `>=`, `==` and `!=` narrow a range:

```py
from basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 100]):
    if x > 9:
        reveal_type(x)  # LiteralRange[10, 100]
    else:
        reveal_type(x)  # LiteralRange[0, 10]
    if 0 <= x < 10:
        reveal_type(x)  # LiteralRange[0, 10]
    if x == 3:
        reveal_type(x)  # Literal[3]
    else:
        reveal_type(x)  # LiteralRange[0, 3] | LiteralRange[4, 100]
```

compared with another range, a branch keeps the values that are possible for at least one value of
the other range:

```py
from basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 100], y: LiteralRange[10, 20]):
    if x > y:
        reveal_type(x)  # LiteralRange[11, 100]
    else:
        reveal_type(x)  # LiteralRange[0, 20]
    if x == y:
        reveal_type(x)  # LiteralRange[10, 20]
    else:
        reveal_type(x)  # LiteralRange[0, 100]
```

a truthiness check removes 0:

```py
from basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 10]):
    if x:
        reveal_type(x)  # LiteralRange[1, 10]
    else:
        reveal_type(x)  # Literal[0]
```

### `in range(...)`

```py
from basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 100], b: bool, n: int):
    if x in range(11):
        reveal_type(x)  # LiteralRange[0, 11]
    if b in range(1, 5):
        reveal_type(b)  # Literal[True]
    if n in range(11):
        reveal_type(n)  # LiteralRange[0, 11]
```

a subclass of `int` can define its own `==`, so narrowing the plain `int` here is not completely
safe. it is not narrowed when `analysis.strict-equality-semantics` is on

`not in range(...)` does not narrow

### plain `int`

a subclass of `int` can also define its own `>`, so `x > 9` does not show that an `int` is at least
10\. it does show that `x` is not one of the exact ints below 10, and those are removed:

```py
def f(x: int):
    if x > 9:
        reveal_type(x)  # int & ~LiteralRange[None, 10]
    else:
        reveal_type(x)  # int & ~LiteralRange[10, None]
    reveal_type(x)  # int
```

in a `.by` file this is displayed as `int & not LiteralRange[None, 10]`

the bound is kept when a value is limited:

```py
def f(x: int):
    if x > 50:
        x = 50
    reveal_type(x)  # int & ~LiteralRange[51, None]
```

`final int`, and a type variable with `int` as its bound, narrow in the same way. an `IntEnum` is
not narrowed

## `range` objects

`range` is generic in the type of its elements:

```py
from collections.abc import Iterable
from basedpython_extensions import LiteralRange

def first[T](xs: Iterable[T]) -> T: ...

reveal_type(range(10))  # range[LiteralRange[0, 10]]
reveal_type(first(range(10)))  # LiteralRange[0, 10]
reveal_type(range(10)[3])  # LiteralRange[0, 10]

digits: Iterable[LiteralRange[0, 10]] = range(10)  # ok
```

`range` as an annotation means `range[int]`. a type argument limits the values:

```py
from basedpython_extensions import LiteralRange

def f(digits: range[LiteralRange[0, 10]]): ...

f(range(10))  # ok
f(range(11))  # error: invalid-argument-type
```

python cannot evaluate `range[int]`. in a `.py` file, write it in quotes or use
`from __future__ import annotations`. the type checker does not report a `range[...]` that python
would evaluate

these calls give a `range[int]`:

- a call with a starred or keyword argument
- a call whose step is always 0, which raises
- a call through another expression, such as `type(r)(10)`

### iteration

an argument can be a range or a union of int literals. an argument whose value is not known only
removes the end that it determines:

```py
from basedpython_extensions import LiteralRange

def f(n: int, stop: LiteralRange[0, 5], xs: list[str]):
    for i in range(stop):
        reveal_type(i)  # LiteralRange[0, 4]
    for i in range(n):
        reveal_type(i)  # LiteralRange[0, None]
    for i in range(len(xs)):
        reveal_type(i)  # LiteralRange[0, None]
    for i in range(10, 0, -1):
        reveal_type(i)  # LiteralRange[1, 11]
```

a loop over a `range(...)` that is never empty is known to run at least once:

```py
from basedpython_extensions import LiteralRange

def f(n: LiteralRange[1, 5]):
    for i in range(n):
        x = i
    reveal_type(x)  # LiteralRange[0, 4]
```

this needs the call to be in the `for` statement. for a `range` in a variable, `x` would be
reported as `possibly-unresolved-reference`

### `in` and `len`

```py
from basedpython_extensions import LiteralRange

def f(n: int, inside: LiteralRange[0, 5]):
    reveal_type(10 in range(11))  # Literal[True]
    reveal_type(inside in range(10))  # Literal[True]
    reveal_type(-1 in range(n))  # Literal[False]
    reveal_type(5 in range(n))  # bool

    reveal_type(len(range(10)))  # Literal[10]
    reveal_type(len(range(inside)))  # LiteralRange[0, 5]
    reveal_type(len(range(n)))  # LiteralRange[0, None]
```

- `in` with a value that is not an int literal, a bool literal or a range is a `bool`
- a length of more than `2**31 - 1` is an `int`, because `len()` may raise `OverflowError`

### steps

a `LiteralRange` has no step, so a loop over `range(0, 10, 2)` gives every value between the ends.
`in` and `len` do use the step:

```py
for i in range(0, 10, 2):
    reveal_type(i)  # LiteralRange[0, 10]

reveal_type(3 in range(0, 10, 2))  # Literal[False]
reveal_type(len(range(1, 10, 2)))  # Literal[5]
```

### joining

a variable that holds one of two ranges combines them. after `r = range(3) if c else range(10)`, a
loop over `r` gives `LiteralRange[0, 10]`, `2 in r` is `Literal[True]`, `5 in r` is `bool`, and
`len(r)` is `LiteralRange[3, 11]`

## loops

when a loop keeps moving an end of a range, that end becomes `None`:

```py
def f(more: bool):
    i = 0
    while more:
        i += 1
        reveal_type(i)  # LiteralRange[1, None]
    reveal_type(i)  # LiteralRange[0, None]
```

a condition inside the loop limits it:

```py
i = 0
while (i := i + 1) < 1_000_000:
    reveal_type(i)  # LiteralRange[1, 1000000]

def f(more: bool):
    x = 0
    while more:
        x += 1
        if x > 100:
            x = 0
    reveal_type(x)  # LiteralRange[0, 101]
```

the same applies to the inferred return type of a recursive function. this one is
`LiteralRange[0, None]`:

```py
def fibonacci(n: int):
    if n == 0:
        return 0
    if n == 1:
        return 1
    return fibonacci(n - 1) + fibonacci(n - 2)
```

some bounds are lost. a loop with `i = (i + 1) % 6` gives `LiteralRange[None, None]`, although the
value is always from 0 to 5

## promotion

a range becomes `int` in the same places as an [int literal](literal-types.md), such as the element
type of a list. a range from an annotation does not:

```py
from basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 10]):
    reveal_type([x])  # list[LiteralRange[0, 10]]
    reveal_type([x + 1])  # list[int]

reveal_type([i for i in range(10)])  # list[int]
```

## template literal types

in a [template literal type](template-literal-types.md), a range matches the decimal form of its
ints:

```by
from basedpython_extensions import LiteralRange

a: f"v{LiteralRange[0, 10]}" = "v5"  # ok
b: f"v{LiteralRange[0, 10]}" = "v50"  # error
c: f"v{LiteralRange[0, 10]}" = "v-1"  # error
```

## at runtime

in a `.by` file, a [type test](identity-swap.md) or a [cast](cast.md#cast-raise-on-a-mismatch) to a range checks the
value:

| basedpython                  | python output                      |
| ---------------------------- | ---------------------------------- |
| `x is LiteralRange[0, 10]`   | `(type(x) is int and 0 <= x <= 9)` |
| `x is LiteralRange[None, 9]` | `(type(x) is int and x <= 8)`      |

so do the [soundness checks](soundness.md)

a type argument that is a range is [recorded](types-at-runtime.md#recorded-type-arguments), so a
[parametric type test](types-at-runtime.md#type-tests) can check it:

```by
from basedpython_extensions import LiteralRange

class Box[T]:
    def __init__(self, value: T):
        self.value = value

def small() -> LiteralRange[0, 3]:
    return 1

def is_small_box(x: object) -> bool:
    return x is Box[LiteralRange[0, 3]]

is_small_box(Box(small()))  # True
is_small_box(Box[int](99))  # False
```

these are not checked:

- `x is range` and `x is range[int]` test for a `range`, but `x is range[LiteralRange[0, 3]]` is an
    `erased-type-check` error
- a cast to a template such as `f"id{LiteralRange[0, 10]}"` only checks for a `str`, and is reported
    as `erased-cast-argument`

in an annotation, `get_type_hints` returns the range

## limitations

- there are no ranges with a step, and no ranges of floats or strings

- the arguments of a `LiteralRange` cannot be type parameters

- an `int` with ranges removed from it cannot be assigned to a union that only accepts it when its
    members are combined:

    ```py
    from typing import Literal
    from basedpython_extensions import LiteralRange
    from ty_extensions import Intersection, Not

    def f(x: Intersection[int, Not[LiteralRange[-3, 0]], Not[LiteralRange[1, 4]]]):
        y: Intersection[int, Not[LiteralRange[-2, 3]]] | Literal[0] = x  # error
    ```
