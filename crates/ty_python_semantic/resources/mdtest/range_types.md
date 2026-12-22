# Integer range types

`LiteralRange[start, stop]` from `basedpython_extensions` is the set of exact `int` values `v` with
`start <= v < stop`. An end written `None` is open.

## Spelling a range

### Display

The bounds read as `range()`'s own arguments, and the display spells them the same way:

```py
from _basedpython_extensions import LiteralRange

def f(
    a: LiteralRange[3, 10],
    b: LiteralRange[10, None],
    c: LiteralRange[None, 0],
    d: LiteralRange[None, None],
    e: LiteralRange[-5, -1],
):
    reveal_type(a)  # revealed: LiteralRange[3, 10]
    reveal_type(b)  # revealed: LiteralRange[10, None]
    reveal_type(c)  # revealed: LiteralRange[None, 0]
    reveal_type(d)  # revealed: LiteralRange[None, None]
    reveal_type(e)  # revealed: LiteralRange[-5, -1]
```

A range of one value is that int literal:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[5, 6], b: LiteralRange[-1, 0]):
    reveal_type(a)  # revealed: Literal[5]
    reveal_type(b)  # revealed: Literal[-1]
```

The ends are `i64`s, except that `stop` may be one past the largest, so that a range ending at the
largest `i64` has a spelling:

```py
from _basedpython_extensions import LiteralRange

def f(
    a: LiteralRange[-9223372036854775808, 0],
    b: LiteralRange[0, 9223372036854775808],
    c: LiteralRange[9223372036854775806, 9223372036854775808],
):
    reveal_type(a)  # revealed: LiteralRange[-9223372036854775808, 0]
    reveal_type(b)  # revealed: LiteralRange[0, 9223372036854775808]
    reveal_type(c)  # revealed: LiteralRange[9223372036854775806, 9223372036854775808]
```

### In a `.by` file

The display is the same in a `.by` file, where the arguments stay values rather than becoming
literal types:

```by
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[3, 10], b: LiteralRange[None, -1]):
    reveal_type(a)  # revealed: LiteralRange[3, 10]
    reveal_type(b)  # revealed: LiteralRange[None, -1]
```

### As a value

Written as a value, a range is a type form, as `Literal[1]` is. `isinstance` does not take one:

```py
from _basedpython_extensions import LiteralRange

reveal_type(LiteralRange[0, 3])  # revealed: <special-form 'LiteralRange[0, 3]'>

def f(x: int):
    isinstance(x, LiteralRange[0, 3])  # error: [invalid-argument-type]
```

`|` joins it into a union, which an alias can name:

```py
from _basedpython_extensions import LiteralRange

R = LiteralRange[0, 3] | None
reveal_type(R)  # revealed: <types.UnionType special-form 'LiteralRange[0, 3] | None'>

def f(x: R):
    reveal_type(x)  # revealed: LiteralRange[0, 3] | None
```

## Invalid ranges

`LiteralRange` takes exactly two arguments:

```py
from _basedpython_extensions import LiteralRange

# error: [invalid-type-form] "Special form `basedpython_extensions.LiteralRange` expected exactly 2 type arguments, got 1"
def f(a: LiteralRange[10]): ...

# error: [invalid-type-form] "Special form `basedpython_extensions.LiteralRange` expected exactly 2 type arguments, got 3"
def g(a: LiteralRange[0, 10, 2]): ...
```

A wrong number of arguments is the only error reported for the form, so a starred tuple, which is
one argument, is reported once:

```py
from _basedpython_extensions import LiteralRange

# error: [invalid-type-form] "Special form `basedpython_extensions.LiteralRange` expected exactly 2 type arguments, got 1"
def f(a: LiteralRange[*(0, 3)]): ...
```

Each argument is an int literal, with or without a `-`, or `None`:

```py
from _basedpython_extensions import LiteralRange

N = 10

# error: [invalid-type-form] "Type arguments for `LiteralRange` must be int literals or `None`"
def f(a: LiteralRange[0, N]): ...

# error: [invalid-type-form] "Type arguments for `LiteralRange` must be int literals or `None`"
def g(a: LiteralRange[True, 10]): ...

# error: [invalid-type-form] "Type arguments for `LiteralRange` must be int literals or `None`"
def h(a: LiteralRange[0.5, 10]): ...

# error: [invalid-type-form] "Type arguments for `LiteralRange` must be int literals or `None`"
def i(a: LiteralRange[int, 10]): ...
```

An empty range would mean `Never`, which has its own spelling:

```py
from _basedpython_extensions import LiteralRange

# error: [invalid-type-form] "A `LiteralRange` must hold at least one value; use `Never`"
def f(a: LiteralRange[5, 5]): ...

# error: [invalid-type-form] "A `LiteralRange` must hold at least one value; use `Never`"
def g(a: LiteralRange[5, 3]): ...
```

An end past `i64` has no representation:

```py
from _basedpython_extensions import LiteralRange

# error: [invalid-type-form] "The start of a `LiteralRange` must be between `-9223372036854775808` and `9223372036854775807`"
def f(a: LiteralRange[9223372036854775808, None]): ...

# error: [invalid-type-form] "The start of a `LiteralRange` must be between `-9223372036854775808` and `9223372036854775807`"
def g(a: LiteralRange[-9223372036854775809, 0]): ...

# error: [invalid-type-form] "The stop of a `LiteralRange` must be between `-9223372036854775808` and `9223372036854775808`"
def h(a: LiteralRange[0, 9223372036854775809]): ...

# error: [invalid-type-form] "A `LiteralRange` open below must stop above `-9223372036854775808`"
def i(a: LiteralRange[None, -9223372036854775808]): ...
```

## Assignability

### Int literals and `int`

A range is a subtype of `int`, and holds the int literals between its ends:

```py
from typing import Literal
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 10]):
    a: int = x
    b: object = x
    c: LiteralRange[0, 100] = x
    d: LiteralRange[None, None] = x
    e: LiteralRange[0, 10] = 0
    g: LiteralRange[0, 10] = 9

    # error: [invalid-assignment]
    h: LiteralRange[0, 5] = x
    # error: [invalid-assignment]
    i: LiteralRange[0, 10] = 10
    # error: [invalid-assignment]
    j: LiteralRange[0, 10] = -1
    # error: [invalid-assignment]
    k: Literal[5] = x
```

### Exact values

The values are exact `int`s, so neither a `bool` nor a value typed `int` is in a range, but a range
is accepted where `final int` is:

```by
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 10], b: bool, i: int):
    # error: [invalid-assignment]
    a: LiteralRange[0, 10] = True
    # error: [invalid-assignment]
    c: LiteralRange[0, 10] = b
    # error: [invalid-assignment]
    d: LiteralRange[None, None] = i
    e: final int = x
```

### Protocols

A protocol `int` satisfies is satisfied by a range:

```py
from typing import SupportsIndex
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 10]):
    a: SupportsIndex = x
```

## Ranges and unions

### Assignability

A range is assignable to a union whose members cover it between them:

```py
from typing import Literal
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 10], y: LiteralRange[0, 3]):
    a: LiteralRange[0, 5] | LiteralRange[5, 10] = x
    b: LiteralRange[0, 4] | Literal[4] | LiteralRange[5, 10] = x
    c: Literal[0, 1, 2] = y
    d: LiteralRange[0, 2] | Literal[2] | str = y
    e: LiteralRange[5, 10] | int = x

    # error: [invalid-assignment]
    g: LiteralRange[0, 5] | LiteralRange[6, 10] = x
    # error: [invalid-assignment]
    h: Literal[0, 2] | str = y
```

A range and the union of the int literals it holds are equivalent:

```py
from typing import Literal
from _basedpython_extensions import LiteralRange
from ty_extensions import static_assert
from ty_extensions._internal import is_equivalent_to, is_subtype_of

static_assert(is_equivalent_to(LiteralRange[0, 2], Literal[0, 1]))
static_assert(is_equivalent_to(LiteralRange[0, 10], LiteralRange[0, 5] | LiteralRange[5, 10]))
static_assert(not is_equivalent_to(LiteralRange[0, 3], Literal[0, 1]))
static_assert(is_subtype_of(Literal[0, 1], LiteralRange[0, 3]))
static_assert(not is_subtype_of(LiteralRange[0, 3], Literal[0, 1]))
```

### Merging members

A union keeps its int literals and ranges as a set of intervals. A range absorbs the int literals
inside it and keeps the others:

```py
from typing import Literal
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 10] | Literal[5, 100], b: Literal[100, 5] | LiteralRange[0, 10]):
    reveal_type(a)  # revealed: LiteralRange[0, 10] | Literal[100]
    reveal_type(b)  # revealed: Literal[100] | LiteralRange[0, 10]
```

A range is absorbed by a wider one:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 10] | LiteralRange[3, 5], b: LiteralRange[3, 5] | LiteralRange[0, 10]):
    reveal_type(a)  # revealed: LiteralRange[0, 10]
    reveal_type(b)  # revealed: LiteralRange[0, 10]
```

Members that overlap or touch merge into one range:

```py
from typing import Literal
from _basedpython_extensions import LiteralRange

def f(
    a: LiteralRange[0, 5] | LiteralRange[3, 10],
    b: LiteralRange[0, 5] | LiteralRange[5, 9],
    c: LiteralRange[0, 5] | Literal[5],
    d: Literal[-1] | LiteralRange[0, 5],
):
    reveal_type(a)  # revealed: LiteralRange[0, 10]
    reveal_type(b)  # revealed: LiteralRange[0, 9]
    reveal_type(c)  # revealed: LiteralRange[0, 6]
    reveal_type(d)  # revealed: LiteralRange[-1, 5]
```

Two int literals do not merge with each other, only with a range, so a union of int literals is
shown as written. A range merges with a run of literals next to it:

```py
from typing import Literal
from _basedpython_extensions import LiteralRange

def f(a: Literal[0, 1], b: Literal[3, 4] | LiteralRange[5, 9], c: Literal[0, 2] | LiteralRange[1, 3]):
    reveal_type(a)  # revealed: Literal[0, 1]
    reveal_type(b)  # revealed: LiteralRange[3, 9]
    reveal_type(c)  # revealed: LiteralRange[0, 3]
```

The members are the same whatever order the literals and ranges are written in:

```py
from typing import Literal
from _basedpython_extensions import LiteralRange

def f(
    a: Literal[0, 1] | LiteralRange[1, 3],
    b: Literal[0] | LiteralRange[1, 3] | Literal[1],
    c: LiteralRange[1, 3] | Literal[1, 0],
    d: Literal[5] | LiteralRange[0, 3] | Literal[3, 10],
    e: Literal[5, 3, 10] | LiteralRange[0, 3],
):
    reveal_type(a)  # revealed: LiteralRange[0, 3]
    reveal_type(b)  # revealed: LiteralRange[0, 3]
    reveal_type(c)  # revealed: LiteralRange[0, 3]
    reveal_type(d)  # revealed: Literal[5, 10] | LiteralRange[0, 4]
    reveal_type(e)  # revealed: Literal[5, 10] | LiteralRange[0, 4]
```

An int literal inferred from an expression is promotable, and one inside an unpromotable range is
absorbed by it:

```py
from _basedpython_extensions import LiteralRange

def f(r: LiteralRange[0, 10], flag: bool):
    reveal_type(r if flag else 5)  # revealed: LiteralRange[0, 10]
    reveal_type(5 if flag else r)  # revealed: LiteralRange[0, 10]
```

### `int`

`int` absorbs every int literal and range in a union:

```py
from typing import Literal
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 10] | int, b: Literal[20] | LiteralRange[0, 10] | int):
    reveal_type(a)  # revealed: int
    reveal_type(b)  # revealed: int
```

### `final int`

So does `final int`:

```by
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 10] | 20 | final int, b: final int | LiteralRange[0, 10]):
    reveal_type(a)  # revealed: final int
    reveal_type(b)  # revealed: final int
```

### The literal limit

A union holds at most 8192 int literals and ranges. Past that, they widen to the one range spanning
all of them, which still holds every value they held:

```py
from typing import Literal

def _(literals_2: Literal[0, 1], flag: bool):
    literals_4 = 2 * literals_2 + literals_2
    literals_16 = 4 * literals_4 + literals_4
    literals_256 = 16 * literals_16 + literals_16
    literals_4096 = 16 * literals_256 + literals_16
    literals_8192 = 2 * literals_4096 + literals_2

    reveal_type(literals_8192 if flag else 8192)  # revealed: LiteralRange[0, 8193]
    reveal_type(literals_8192 if flag else -5)  # revealed: LiteralRange[-5, 8192]
```

a value that reaches the union after it has widened joins the range, so the same values give the
same range in whatever order they come:

```py
from typing import Literal

Digit = Literal[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]

def _(a: Digit, b: Digit, c: Digit, d: Digit):
    high = (a * 10 + b) << 8
    low = c * 10 + d

    reveal_type(low | high)  # revealed: LiteralRange[0, 25444]
    reveal_type((99 << 8) - high + low)  # revealed: LiteralRange[0, 25444]
```

### A widened range another member absorbs

a member that absorbs the widened range takes it out of the union, and the int literals after it
start a set of their own, which is not widened:

```by
from typing import Literal, Union
from _basedpython_extensions import LiteralRange
from ty_extensions import Intersection, Not

Positive = Intersection[int, Not[LiteralRange[None, 0]]]

def _(bits: Literal[0, 1]):
    bits_4 = 2 * bits + bits
    bits_16 = 4 * bits_4 + bits_4
    bits_256 = 16 * bits_16 + bits_16
    bits_4096 = 16 * bits_256 + bits_16
    evens = 2 * bits_4096 + 2
    odds = 2 * bits_4096 + 3

    def f(x: Union[typeof evens, typeof odds, Literal[9000], Positive, Literal[-7], Literal[-100]]):
        reveal_type(x)  # revealed: (int & not LiteralRange[None, 0]) | -7 | -100
```

### Joining intersections

Two intersections with the same positive part, whose negative parts differ only in their int
literals and ranges, join into one that leaves out only the values both leave out:

```py
from typing import Literal
from _basedpython_extensions import LiteralRange
from ty_extensions import Intersection, Not

def f(
    a: Intersection[int, Not[LiteralRange[None, 10]]] | Intersection[int, Not[LiteralRange[10, None]]],
    b: Intersection[int, Not[LiteralRange[0, 10]]] | Intersection[int, Not[LiteralRange[5, 15]]],
    c: Intersection[int, Not[Literal[5]]] | Intersection[int, Not[LiteralRange[0, 3]]],
    d: Intersection[int, Not[LiteralRange[0, 10]], Not[Literal[20]]] | Intersection[int, Not[LiteralRange[5, 15]]],
):
    reveal_type(a)  # revealed: int
    reveal_type(b)  # revealed: int & ~LiteralRange[5, 10]
    reveal_type(c)  # revealed: int
    reveal_type(d)  # revealed: int & ~LiteralRange[5, 10]
```

The joined intersection can absorb other members of the union:

```py
from _basedpython_extensions import LiteralRange
from ty_extensions import Intersection, Not

def f(
    a: LiteralRange[0, 5] | Intersection[int, Not[LiteralRange[None, 10]]] | Intersection[int, Not[LiteralRange[10, None]]],
):
    reveal_type(a)  # revealed: int
```

An int literal or range joined with an intersection that excludes some of its values leaves the
exclusion as it is, so a join gives one type whichever order its members arrive in:

```py
from typing import Literal
from _basedpython_extensions import LiteralRange
from ty_extensions import Intersection, Not

def f(x: int, flag: bool) -> Intersection[int, Not[LiteralRange[0, 10]]] | Literal[0, 5]:
    y = x if x < 0 or x >= 10 else 0
    reveal_type(y)  # revealed: (int & ~LiteralRange[0, 10]) | Literal[0]
    z = y if flag else 5
    reveal_type(z)  # revealed: (int & ~LiteralRange[0, 10]) | Literal[0, 5]
    return z  # ok
```

## Disjointness

```py
from typing import Literal
from typing_extensions import LiteralString
from _basedpython_extensions import LiteralRange
from ty_extensions import static_assert
from ty_extensions._internal import is_disjoint_from

static_assert(is_disjoint_from(LiteralRange[0, 10], Literal[10]))
static_assert(is_disjoint_from(LiteralRange[0, 10], Literal[-1]))
static_assert(not is_disjoint_from(LiteralRange[0, 10], Literal[5]))

static_assert(is_disjoint_from(LiteralRange[0, 10], LiteralRange[10, 20]))
static_assert(not is_disjoint_from(LiteralRange[0, 10], LiteralRange[9, 20]))
static_assert(not is_disjoint_from(LiteralRange[None, None], LiteralRange[9, 20]))

static_assert(is_disjoint_from(LiteralRange[0, 10], Literal[True]))
static_assert(is_disjoint_from(LiteralRange[0, 10], Literal[False]))
static_assert(is_disjoint_from(LiteralRange[0, 10], bool))
static_assert(is_disjoint_from(LiteralRange[0, 10], str))
static_assert(is_disjoint_from(LiteralRange[0, 10], Literal["a"]))
static_assert(is_disjoint_from(LiteralRange[0, 10], LiteralString))

static_assert(not is_disjoint_from(LiteralRange[0, 10], int))
static_assert(not is_disjoint_from(LiteralRange[0, 10], object))
```

## Intersections

### Ranges and int literals

The overlap of two ranges is a range, an int literal or `Never`:

```py
from typing import Literal
from _basedpython_extensions import LiteralRange
from ty_extensions import Intersection

def f(
    a: Intersection[LiteralRange[0, 10], LiteralRange[5, 20]],
    b: Intersection[LiteralRange[0, 10], LiteralRange[9, 20]],
    c: Intersection[LiteralRange[0, 10], LiteralRange[10, 20]],
    d: Intersection[LiteralRange[0, 10], LiteralRange[2, 4]],
    e: Intersection[LiteralRange[None, 10], LiteralRange[0, None]],
):
    reveal_type(a)  # revealed: LiteralRange[5, 10]
    reveal_type(b)  # revealed: Literal[9]
    reveal_type(c)  # revealed: Never
    reveal_type(d)  # revealed: LiteralRange[2, 4]
    reveal_type(e)  # revealed: LiteralRange[0, 10]
```

A range and an int literal intersect to the literal or `Never`, a range and `int` to the range, and
a range and a `bool` literal to `Never`:

```py
from typing import Literal
from _basedpython_extensions import LiteralRange
from ty_extensions import Intersection

def f(
    a: Intersection[LiteralRange[0, 10], Literal[5]],
    b: Intersection[LiteralRange[0, 10], Literal[10]],
    c: Intersection[LiteralRange[0, 10], int],
    d: Intersection[LiteralRange[0, 10], Literal[True]],
    e: Intersection[LiteralRange[0, 10], bool],
):
    reveal_type(a)  # revealed: Literal[5]
    reveal_type(b)  # revealed: Never
    reveal_type(c)  # revealed: LiteralRange[0, 10]
    reveal_type(d)  # revealed: Never
    reveal_type(e)  # revealed: Never
```

### `final int`

```by
from _basedpython_extensions import LiteralRange
from ty_extensions import Intersection

def f(a: Intersection[LiteralRange[0, 10], final int]):
    reveal_type(a)  # revealed: LiteralRange[0, 10]
```

### Negation

A negated int literal or range cuts its values out of a range, leaving at most two pieces:

```py
from typing import Literal
from _basedpython_extensions import LiteralRange
from ty_extensions import Intersection, Not

def f(
    a: Intersection[LiteralRange[0, 10], Not[Literal[5]]],
    b: Intersection[LiteralRange[0, 10], Not[Literal[0]]],
    c: Intersection[LiteralRange[0, 10], Not[Literal[20]]],
    d: Intersection[LiteralRange[0, 10], Not[LiteralRange[3, 5]]],
    e: Intersection[LiteralRange[0, 10], Not[LiteralRange[5, None]]],
    g: Intersection[LiteralRange[0, 10], Not[LiteralRange[None, None]]],
    h: Intersection[LiteralRange[0, 2], Not[Literal[0]]],
    i: Intersection[LiteralRange[0, 10], Not[Literal[3]], Not[Literal[7]]],
):
    reveal_type(a)  # revealed: LiteralRange[0, 5] | LiteralRange[6, 10]
    reveal_type(b)  # revealed: LiteralRange[1, 10]
    reveal_type(c)  # revealed: LiteralRange[0, 10]
    reveal_type(d)  # revealed: LiteralRange[0, 3] | LiteralRange[5, 10]
    reveal_type(e)  # revealed: LiteralRange[0, 5]
    reveal_type(g)  # revealed: Never
    reveal_type(h)  # revealed: Literal[1]
    reveal_type(i)  # revealed: LiteralRange[0, 3] | LiteralRange[4, 7] | LiteralRange[8, 10]
```

An int literal and a negated range intersect to the literal or `Never`:

```py
from typing import Literal
from _basedpython_extensions import LiteralRange
from ty_extensions import Intersection, Not

def f(
    a: Intersection[Literal[5], Not[LiteralRange[0, 10]]],
    b: Intersection[Literal[15], Not[LiteralRange[0, 10]]],
):
    reveal_type(a)  # revealed: Never
    reveal_type(b)  # revealed: Literal[15]
```

`int` without a range is the exact ints outside it together with every instance of a subclass of
`int`, which no range describes, so it stays as written:

```py
from _basedpython_extensions import LiteralRange
from ty_extensions import Intersection, Not

def f(a: Intersection[int, Not[LiteralRange[0, 10]]]):
    reveal_type(a)  # revealed: int & ~LiteralRange[0, 10]
```

### `AlwaysTruthy` and `AlwaysFalsy`

0 is the only falsy int, so a range's truthy values are the range without 0, and its falsy values
are `Literal[0]` or none:

```py
from _basedpython_extensions import LiteralRange
from ty_extensions import AlwaysFalsy, AlwaysTruthy, Intersection, Not

def f(
    a: Intersection[LiteralRange[0, 10], AlwaysTruthy],
    b: Intersection[LiteralRange[-5, 5], AlwaysTruthy],
    c: Intersection[LiteralRange[0, 10], AlwaysFalsy],
    d: Intersection[LiteralRange[1, 10], AlwaysFalsy],
    e: Intersection[LiteralRange[-5, 5], Not[AlwaysFalsy]],
    g: Intersection[LiteralRange[-5, 5], Not[AlwaysTruthy]],
):
    reveal_type(a)  # revealed: LiteralRange[1, 10]
    reveal_type(b)  # revealed: LiteralRange[-5, 0] | LiteralRange[1, 5]
    reveal_type(c)  # revealed: Literal[0]
    reveal_type(d)  # revealed: Never
    reveal_type(e)  # revealed: LiteralRange[-5, 0] | LiteralRange[1, 5]
    reveal_type(g)  # revealed: Literal[0]
```

## Truthiness

A range is always truthy when 0 is outside it:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[1, 10], b: LiteralRange[None, 0], c: LiteralRange[0, 10]):
    reveal_type(bool(a))  # revealed: Literal[True]
    reveal_type(bool(b))  # revealed: Literal[True]
    reveal_type(bool(c))  # revealed: bool
```

So a truthiness check narrows a range to its truthy and falsy values:

```py
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 10]):
    if x:
        reveal_type(x)  # revealed: LiteralRange[1, 10]
    else:
        reveal_type(x)  # revealed: Literal[0]
```

## Arithmetic

An operation with a range operand folds on the ends of the interval, where the other operand is an
int literal, a bool literal (as its value) or a range. The result holds every value the operation
can give.

### Addition and subtraction

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 10], b: LiteralRange[-5, 5]):
    reveal_type(a + 1)  # revealed: LiteralRange[1, 11]
    reveal_type(1 + a)  # revealed: LiteralRange[1, 11]
    reveal_type(a + b)  # revealed: LiteralRange[-5, 14]
    reveal_type(a - b)  # revealed: LiteralRange[-4, 15]
    reveal_type(10 - a)  # revealed: LiteralRange[1, 11]
    reveal_type(a - a)  # revealed: LiteralRange[-9, 10]
```

An open end stays open:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, None], b: LiteralRange[None, 0]):
    reveal_type(a + 1)  # revealed: LiteralRange[1, None]
    reveal_type(a - b)  # revealed: LiteralRange[1, None]
    reveal_type(a + b)  # revealed: LiteralRange[None, None]
```

### Multiplication

The result spans the smallest and largest of the products of the ends:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[-2, 3], b: LiteralRange[3, 5]):
    reveal_type(a * b)  # revealed: LiteralRange[-8, 9]
    reveal_type(b * 2)  # revealed: LiteralRange[6, 9]
    reveal_type(b * -1)  # revealed: LiteralRange[-4, -2]
    reveal_type(a * 0)  # revealed: Literal[0]
```

Zero times an open end is zero:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, None], b: LiteralRange[None, 0]):
    reveal_type(a * 2)  # revealed: LiteralRange[0, None]
    reveal_type(a * b)  # revealed: LiteralRange[None, 1]
    reveal_type(b * b)  # revealed: LiteralRange[1, None]
    reveal_type(a * 0)  # revealed: Literal[0]
```

### Floor division

Floor division rounds towards negative infinity, as it does on int literals:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 10], b: LiteralRange[2, 4], n: LiteralRange[-4, -1]):
    reveal_type(a // 2)  # revealed: LiteralRange[0, 5]
    reveal_type(a // b)  # revealed: LiteralRange[0, 5]
    reveal_type(a // n)  # revealed: LiteralRange[-5, 1]
    reveal_type(-7 // b)  # revealed: LiteralRange[-4, -2]
```

Dividing by an open end of the divisor gives 0 for a non-negative dividend and -1 for a negative
one:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[-3, 10], b: LiteralRange[1, None], n: LiteralRange[None, 0]):
    reveal_type(a // b)  # revealed: LiteralRange[-3, 10]
    reveal_type(a // n)  # revealed: LiteralRange[-9, 4]
    reveal_type(b // 2)  # revealed: LiteralRange[0, None]
```

A divisor that may be 0 gives `int`, as dividing by 0 raises:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 10], z: LiteralRange[-1, 2]):
    reveal_type(a // z)  # revealed: int
    reveal_type(10 // z)  # revealed: int
    # error: [division-by-zero] "Cannot floor divide object of type `LiteralRange[0, 10]` by zero"
    reveal_type(a // 0)  # revealed: int
```

### Modulo

The result has the sign of the divisor and is smaller than it in magnitude:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 100], b: LiteralRange[3, 6], n: LiteralRange[-6, -2], c: LiteralRange[1, None]):
    reveal_type(a % 10)  # revealed: LiteralRange[0, 10]
    reveal_type(a % b)  # revealed: LiteralRange[0, 5]
    reveal_type(a % n)  # revealed: LiteralRange[-5, 1]
    reveal_type(a % -10)  # revealed: LiteralRange[-9, 1]
    reveal_type(a % c)  # revealed: LiteralRange[0, None]
```

A dividend inside one period of a one-value divisor is shifted into the result:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[12, 15], b: LiteralRange[-8, -5]):
    reveal_type(a % 10)  # revealed: LiteralRange[2, 5]
    reveal_type(b % 10)  # revealed: LiteralRange[2, 5]
    reveal_type(a % -10)  # revealed: LiteralRange[-8, -5]
```

A divisor that may be 0 gives `int`:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 10], z: LiteralRange[0, 3]):
    reveal_type(a % z)  # revealed: int
```

### Unary operators

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 10], b: LiteralRange[None, 0]):
    reveal_type(-a)  # revealed: LiteralRange[-9, 1]
    reveal_type(+a)  # revealed: LiteralRange[0, 10]
    reveal_type(~a)  # revealed: LiteralRange[-10, 0]
    reveal_type(-b)  # revealed: LiteralRange[1, None]
```

### Overflow

An end that overflows `i64` opens, since the true value lies past anything `i64` can bound:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 9223372036854775808], b: LiteralRange[-9223372036854775808, 0]):
    reveal_type(a + 1)  # revealed: LiteralRange[1, None]
    reveal_type(a * 2)  # revealed: LiteralRange[0, None]
    reveal_type(b - 1)  # revealed: LiteralRange[None, -1]
    reveal_type(-b)  # revealed: LiteralRange[1, None]
    reveal_type(-a)  # revealed: LiteralRange[-9223372036854775807, 1]
```

### Bool operands

A bool counts as its value:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 10]):
    reveal_type(a + True)  # revealed: LiteralRange[1, 11]
    reveal_type(False + a)  # revealed: LiteralRange[0, 10]
    reveal_type(a * True)  # revealed: LiteralRange[0, 10]
```

### Operations that are not folded

`**`, true division, the bitwise operators and the shifts go through `int`, as does an operation
with any other literal:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 10]):
    reveal_type(a**2)  # revealed: int
    reveal_type(a / 2)  # revealed: float
    reveal_type(a & 1)  # revealed: int
    reveal_type(a << 1)  # revealed: int
    reveal_type(a + 1.5)  # revealed: float
    reveal_type(a * "ab")  # revealed: LiteralString
```

### In a type expression

A [symbolic type operation](./basedpython_symbolic_type_ops.md) folds a range as a value expression
does:

```by
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 10] + 1, b: LiteralRange[0, 10] * LiteralRange[0, 10], c: -LiteralRange[0, 10]):
    reveal_type(a)  # revealed: LiteralRange[1, 11]
    reveal_type(b)  # revealed: LiteralRange[0, 82]
    reveal_type(c)  # revealed: LiteralRange[-9, 1]
```

## Comparisons

A comparison between a range and an int literal, a bool literal or a range is `Literal[True]` when
every pair of values compares true, `Literal[False]` when none does, and `bool` otherwise.

### Ordering

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 10], b: LiteralRange[10, 20], c: LiteralRange[5, 15]):
    reveal_type(a < 10)  # revealed: Literal[True]
    reveal_type(a <= 9)  # revealed: Literal[True]
    reveal_type(a > 9)  # revealed: Literal[False]
    reveal_type(a >= 0)  # revealed: Literal[True]
    reveal_type(a < b)  # revealed: Literal[True]
    reveal_type(b <= a)  # revealed: Literal[False]
    reveal_type(a < c)  # revealed: bool
    reveal_type(a > 5)  # revealed: bool
```

An open end compares past every value:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, None], b: LiteralRange[None, 0]):
    reveal_type(a >= 0)  # revealed: Literal[True]
    reveal_type(a < 0)  # revealed: Literal[False]
    reveal_type(b < a)  # revealed: Literal[True]
    reveal_type(a < 1000)  # revealed: bool
```

### Equality

A range equals another operand for every pair of values only when both hold the same one value,
which a range never does, so equality folds to `Literal[False]` or `bool`:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 10], b: LiteralRange[5, 15], c: LiteralRange[10, 20]):
    reveal_type(a == 20)  # revealed: Literal[False]
    reveal_type(a != 20)  # revealed: Literal[True]
    reveal_type(a == 5)  # revealed: bool
    reveal_type(a == b)  # revealed: bool
    reveal_type(a == c)  # revealed: Literal[False]
    reveal_type(a != c)  # revealed: Literal[True]
```

### Bool operands

A bool counts as its value:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 5], b: LiteralRange[2, 5]):
    reveal_type(a == True)  # revealed: bool
    reveal_type(b == True)  # revealed: Literal[False]
    reveal_type(b > True)  # revealed: Literal[True]
```

### Other operands

A comparison with any other operand keeps the dispatch of `int`:

```py
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 5], n: int):
    reveal_type(a < 1.5)  # revealed: bool
    reveal_type(a < n)  # revealed: bool
```

### In a type expression

```by
from _basedpython_extensions import LiteralRange

def f(a: LiteralRange[0, 10] < 10, b: LiteralRange[0, 10] == LiteralRange[5, 15]):
    reveal_type(a)  # revealed: True
    reveal_type(b)  # revealed: bool
```

## Promotion

A range promotes to `int` wherever an int literal does. A range written in an annotation is not
promoted, as an int literal written in one is not:

```py
from typing import Literal
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 10], y: Literal[5]):
    reveal_type([x])  # revealed: list[LiteralRange[0, 10]]
    reveal_type([y])  # revealed: list[Literal[5]]
```

The result of an operation is promotable, as the result of an operation on int literals is:

```py
from typing import Literal
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 10], y: Literal[5]):
    reveal_type([x + 1])  # revealed: list[int]
    reveal_type([y + 1])  # revealed: list[int]
```

## Templates

A range in a template hole holds the decimal spellings of the ints inside it, so a template whose
hole is `int` is wider:

```by
from _basedpython_extensions import LiteralRange

def f(a: f"v{LiteralRange[0, 10]}", b: f"v{int}", c: f"v{LiteralRange[0, 100]}"):
    d: f"v{int}" = a
    e: f"v{LiteralRange[0, 100]}" = a
    # error: [invalid-assignment]
    g: f"v{LiteralRange[0, 10]}" = b
    # error: [invalid-assignment]
    h: f"v{LiteralRange[0, 10]}" = c

i: f"v{LiteralRange[0, 10]}" = "v5"
# error: [invalid-assignment]
j: f"v{LiteralRange[0, 10]}" = "v50"
# error: [invalid-assignment]
k: f"v{LiteralRange[0, 10]}" = "v-1"
```

A range open at both ends holds every exact int, so its hole holds the same strings as an `int`
hole, and the two templates are equivalent:

```by
from _basedpython_extensions import LiteralRange
from ty_extensions import static_assert
from ty_extensions._internal import is_equivalent_to

def f(a: f"v{LiteralRange[None, None]}", b: f"v{int}"):
    c: f"v{int}" = a  # ok
    d: f"v{LiteralRange[None, None]}" = b  # ok

static_assert(is_equivalent_to(f"v{LiteralRange[None, None]}", f"v{int}"))
```

## Checked casts

A range target is checked at runtime by the value's class and its ends, so it needs no
`erased-cast-argument`:

```by
from _basedpython_extensions import LiteralRange

def f(a: object):
    b = a cast! LiteralRange[0, 10]
    reveal_type(b)  # revealed: LiteralRange[0, 10]
    c = a cast? LiteralRange[None, 0]
    reveal_type(c)  # revealed: LiteralRange[None, 0] | None
```

A template hole holding a range has no regular expression to check it with, so a cast to that
template can check only that the value is a `str`:

```by
from _basedpython_extensions import LiteralRange

def f(a: object):
    # error: [erased-cast-argument] "The pattern of `f"id{LiteralRange[0, 10]}"` is not checked at runtime"
    b = a cast! f"id{LiteralRange[0, 10]}"
    # error: [erased-cast-argument] "The pattern of `f"id{LiteralRange[0, 10]}"` is not checked at runtime"
    c = a cast! LiteralRange[0, 3] | f"id{LiteralRange[0, 10]}"
```

## Loops

A loop that grows an int must still reach a fixed point, and a range can grow without bound as one
union member, so no limit on the number of members stops it. After the first few rounds of the
fixed-point iteration, a range end that was not an end of a range in the previous round is growing,
and opens. An int literal of the previous round counts as a range of one value, but only for a range
that holds no range of the previous round.

### A counting loop

A counting loop grows literals until the union limit widens them to the range spanning them. Its
lower end, 0, was a literal of the previous round and stays, its upper end is new and opens:

```py
def cond() -> bool:
    return True

i = 0
while cond():
    i += 1
    reveal_type(i)  # revealed: LiteralRange[1, None]
reveal_type(i)  # revealed: LiteralRange[0, None]
```

Counting down opens the lower end:

```py
def cond() -> bool:
    return True

i = 10
while cond():
    i -= 2
reveal_type(i)  # revealed: Literal[10] | LiteralRange[None, 9]
```

### A loop that cycles through a few values

Literals are not widened, so a loop toggling between two values keeps them:

```py
def cond() -> bool:
    return True

i = 0
while cond():
    i = 1 - i
reveal_type(i)  # revealed: Literal[0, 1]
```

A loop cycling through more values than the union limit reaches the range spanning them before every
value has appeared, so its ends are still moving and open, although every value lies between 0 and
5\. The assigned value `(i + 1) % 6` is widened on its own: its values 1 to 5 open above, and when 0
joins them its lower end moves too:

```py
def cond() -> bool:
    return True

i = 0
while cond():
    i = (i + 1) % 6
reveal_type(i)  # revealed: LiteralRange[None, None]
```

### A range that stays put

A range whose ends do not move between rounds is kept:

```py
from _basedpython_extensions import LiteralRange

def cond() -> bool:
    return True

def f(r: LiteralRange[0, 3]):
    x = 0
    while cond():
        x = (x + r) % 4
    reveal_type(x)  # revealed: LiteralRange[0, 4]
```

A range assigned in a nested loop holds the literal from before the loops, so nothing grows:

```py
from _basedpython_extensions import LiteralRange

def cond() -> bool:
    return True

def f(rs: list[LiteralRange[0, 3]]):
    x = 0
    while cond():
        for r in rs:
            x = r
    reveal_type(x)  # revealed: LiteralRange[0, 3]
```

### A range nested in a tuple

A growing range opens wherever it sits:

```py
def cond() -> bool:
    return True

i = 0
t = (0, "a")
while cond():
    i += 1
    t = (i, "a")
reveal_type(t)  # revealed: tuple[Literal[0], Literal["a"]] | tuple[LiteralRange[1, None], Literal["a"]]
```

### A new literal in an invariant type argument

An invariant type argument holding a growing range is given up, since no wider range can stand in
for it. An int literal is not a growing range, even one that first appears after several rounds, so
an argument holding it is kept. Here `Literal[1]` reaches `f1`'s return type only through four other
functions:

```py
from typing import Generic, Literal, TypeVar

T = TypeVar("T")

class Box(Generic[T]):
    v: T

def zero() -> Box[Literal[0]]:
    raise NotImplementedError

def one() -> Box[Literal[1]]:
    raise NotImplementedError

def f1(n: int):
    if n == 0:
        return zero()
    return f2(n - 1)

def f2(n: int):
    if n == 0:
        return f1(n)
    return f3(n - 1)

def f3(n: int):
    if n == 0:
        return f2(n)
    return f4(n - 1)

def f4(n: int):
    if n == 0:
        return f3(n)
    return f5(n - 1)

def f5(n: int):
    if n == 0:
        return f4(n)
    return one()

reveal_type(f1(3))  # revealed: Box[Literal[0]] | Box[Literal[1]]
```

### A range that grows into a literal

A literal is never widened, so a loop can put a new literal just past a range in every round, and
the range can take it in on the next round. Once a range holds a range of the previous round, only
the ends of the previous round's ranges keep its ends, so an end that reached a literal still opens.
Here `a > 0` decides whether `b` changes, and `b` decides how `a` grows, so every round leaves `a` a
range with a new literal just past it:

```py
def cond() -> bool:
    return True

a = -1
b = -1
while cond():
    a = a + b
    if a > 0:
        b = 2
reveal_type(a)  # revealed: LiteralRange[None, None]
reveal_type(b)  # revealed: Literal[-1, 2]
```

The same holds when the comparison only decides which of two increments runs:

```py
def f(flag: bool):
    j = 9
    while flag:
        if j > 2:
            j += 3
        j += 5
    reveal_type(j)  # revealed: Literal[9] | LiteralRange[17, None]
```

and for a function whose return value is built from its own return value:

```py
def cond() -> bool:
    return True

def r():
    if cond():
        return -1
    v = r() - 2
    if v > 0:
        return 5
    return v

reveal_type(r())  # revealed: LiteralRange[None, 6]
```

## `range` objects

A `range(...)` call records what it knew about each argument: the int literals, bool literals and
ranges the argument's type allows, or nothing when its type is anything else. The `range` object is
one choice of these values, so what the instance says about iteration, `in` and `len` holds for
every choice.

`range` is generic in the type of its elements, `range[Element]`, with `Element` an `int` type that
defaults to `int`, and a call is the `range` of the values it yields.

### Iteration

Iterating gives the smallest range holding every value some choice of the arguments yields:

```py
reveal_type([*range(10)])  # revealed: list[int]

for i in range(10):
    reveal_type(i)  # revealed: LiteralRange[0, 10]

for i in range(3, 10):
    reveal_type(i)  # revealed: LiteralRange[3, 10]
```

A bool argument counts as its value:

```py
for i in range(True):
    reveal_type(i)  # revealed: Literal[0]
```

An argument that is a range or a union of int literals contributes every value it holds:

```py
from typing import Literal
from _basedpython_extensions import LiteralRange

def f(stop: LiteralRange[0, 5], start: LiteralRange[0, 5], far: LiteralRange[10, 20], two: Literal[2, 7]):
    for i in range(stop):
        reveal_type(i)  # revealed: LiteralRange[0, 4]
    for i in range(start, far):
        reveal_type(i)  # revealed: LiteralRange[0, 19]
    for i in range(two):
        reveal_type(i)  # revealed: LiteralRange[0, 7]
```

An argument whose values are unknown opens only the end it bounds, since a range yields exact ints
whatever its arguments were:

```py
def f(n: int, xs: list[str]):
    for i in range(n):
        reveal_type(i)  # revealed: LiteralRange[0, None]
    for i in range(len(xs)):
        reveal_type(i)  # revealed: LiteralRange[0, None]
    for i in range(n, 10):
        reveal_type(i)  # revealed: LiteralRange[None, 10]
```

### A `range` of its values

Anything that reads a range's elements sees the values the call yields: a generic call solves its
type parameter to them, and the range is accepted where an iterable of them is expected:

```py
from collections.abc import Iterable
from typing import TypeVar
from _basedpython_extensions import LiteralRange

T = TypeVar("T")

def first(xs: Iterable[T]) -> T:
    raise NotImplementedError

r = range(10)
reveal_type(r)  # revealed: range[LiteralRange[0, 10]]
reveal_type(first(r))  # revealed: LiteralRange[0, 10]
reveal_type(r[3])  # revealed: LiteralRange[0, 10]
reveal_type(r[2:])  # revealed: range[LiteralRange[0, 10]]
reveal_type(reversed(r))  # revealed: Iterator[LiteralRange[0, 10]]
reveal_type(max(r))  # revealed: LiteralRange[0, 10]

digits: Iterable[LiteralRange[0, 10]] = range(10)  # ok
small: Iterable[LiteralRange[0, 5]] = range(10)  # error: [invalid-assignment]
```

`range` written as a type is `range[int]`, every range, and a type argument narrows it to the ranges
whose values it holds:

```py
from _basedpython_extensions import LiteralRange

def f(any_range: range, digits: range[LiteralRange[0, 10]]):
    reveal_type(any_range)  # revealed: range[int]
    for i in digits:
        reveal_type(i)  # revealed: LiteralRange[0, 10]

f(range(-5, 5), range(10))  # ok
f(range(3), range(11))  # error: [invalid-argument-type]
```

Only a call of `range` itself is given its values. A range built through another expression that
evaluates to the class, such as the type of an existing range, holds whatever its arguments give, so
it is a `range[int]`:

```py
r = range(3)
reveal_type(type(r)(10))  # revealed: range[int]
reveal_type(r.__class__(10))  # revealed: range[int]
```

`range` has no `__class_getitem__`: it is a `Sequence` by registration rather than by inheritance,
so reading the attribute raises `AttributeError`, and so does `range[int]` at runtime. No read of it
gives a value:

```py
reveal_type(range.__class_getitem__)  # revealed: Never
```

### Steps

A step keeps the values between the ends, without the gaps between them:

```py
for i in range(0, 10, 2):
    reveal_type(i)  # revealed: LiteralRange[0, 10]
```

A negative step counts down, from `start` to `stop + 1`:

```py
for i in range(10, 0, -1):
    reveal_type(i)  # revealed: LiteralRange[1, 11]
```

A step of unknown sign gives the values of both directions. Here only counting up yields any:

```py
def f(step: int):
    for i in range(0, 10, step):
        reveal_type(i)  # revealed: LiteralRange[0, 10]
    for i in range(10, 0, step):
        reveal_type(i)  # revealed: LiteralRange[1, 11]
```

A step of 0 raises, so a call whose step can only be 0 is a plain `range`:

```py
from typing import Literal

for i in range(0, 10, 0):
    reveal_type(i)  # revealed: int

def f(step: Literal[0, False]):
    for i in range(0, 10, step):
        reveal_type(i)  # revealed: int
```

### Empty ranges

A range known to be empty yields nothing:

```py
def f(n: int):
    reveal_type([*range(0)])  # revealed: list[Never]
    reveal_type([*range(5, 0)])  # revealed: list[Never]
    reveal_type([*range(0, 5, -1)])  # revealed: list[Never]
    reveal_type(bool(range(0)))  # revealed: Literal[False]
    reveal_type(bool(range(3)))  # revealed: Literal[True]
    reveal_type(bool(range(n)))  # revealed: bool
```

A range known to be non-empty runs the body of a `for` loop at least once:

```py
from _basedpython_extensions import LiteralRange

def f(n: LiteralRange[1, 5]):
    for i in range(n):
        x = i
    reveal_type(x)  # revealed: LiteralRange[0, 4]
```

### Membership

`in` is answered by arithmetic for an int literal, a bool literal or a range: it is true when the
value lies in every range the arguments allow, and false when it lies in none:

```py
reveal_type(10 in range(11))  # revealed: Literal[True]
reveal_type(11 in range(11))  # revealed: Literal[False]
reveal_type(-1 in range(11))  # revealed: Literal[False]
reveal_type(11 not in range(11))  # revealed: Literal[True]
reveal_type(5 in range(10, 0, -1))  # revealed: Literal[True]
reveal_type(0 in range(10, 0, -1))  # revealed: Literal[False]
```

A bool is compared as its value, as `range.__contains__` does:

```py
reveal_type(True in range(2))  # revealed: Literal[True]
reveal_type(False in range(1, 3))  # revealed: Literal[False]
```

When `start` and `step` are literals, the step decides too:

```py
reveal_type(4 in range(0, 10, 2))  # revealed: Literal[True]
reveal_type(3 in range(0, 10, 2))  # revealed: Literal[False]
reveal_type(9 in range(10, 0, -3))  # revealed: Literal[False]
reveal_type(7 in range(10, 0, -3))  # revealed: Literal[True]
```

A value that lies in some of the ranges, or a range that only partly overlaps, gives `bool`:

```py
from _basedpython_extensions import LiteralRange

def f(n: int, step: int, inside: LiteralRange[0, 5], straddling: LiteralRange[5, 15]):
    reveal_type(inside in range(10))  # revealed: Literal[True]
    reveal_type(straddling in range(10))  # revealed: bool
    reveal_type(inside in range(20, 30))  # revealed: Literal[False]
    reveal_type(5 in range(n))  # revealed: bool
    reveal_type(-1 in range(n))  # revealed: Literal[False]
    reveal_type(3 in range(1, 10, step))  # revealed: bool
    reveal_type(inside in range(0, 10, 2))  # revealed: bool
```

`range.__contains__` compares anything other than an exact int or bool with each element by `==`, so
`1.0 in range(3)` is true. Such a value keeps the `bool` of `range.__contains__`:

```py
def f(n: int):
    reveal_type(1.0 in range(3))  # revealed: bool
    reveal_type(n in range(3))  # revealed: bool
```

### `len`

`len()` gives the length, or the smallest range holding every length the arguments allow:

```py
from _basedpython_extensions import LiteralRange

def f(n: int, stop: LiteralRange[0, 5], step: int):
    reveal_type(len(range(10)))  # revealed: Literal[10]
    reveal_type(len(range(1, 10, 2)))  # revealed: Literal[5]
    reveal_type(len(range(10, 0, -3)))  # revealed: Literal[4]
    reveal_type(len(range(5, 0)))  # revealed: Literal[0]
    reveal_type(len(range(stop)))  # revealed: LiteralRange[0, 5]
    reveal_type(len(range(n)))  # revealed: LiteralRange[0, None]
    reveal_type(len(range(1, 10, step)))  # revealed: LiteralRange[0, 10]
```

`len()` raises `OverflowError` for a length past `sys.maxsize`, which is `2**31 - 1` on some
platforms, so a longer length is no literal:

```py
reveal_type(len(range(2**31 - 1)))  # revealed: Literal[2147483647]
reveal_type(len(range(2**31)))  # revealed: int
```

### Identity

Two different instances can describe the same `range` object, so `is` between them is not folded
unless no range is one both stand for:

```py
def f(c: bool):
    r1 = range(3)
    r2 = r1 if c else range(5)
    reveal_type(r1 is r2)  # revealed: bool
    reveal_type(range(3) is range(5))  # revealed: Literal[False]
```

### Joining instances

Two instances meeting in a union join into one whose argument sets are the joins of theirs:

```py
def f(c: bool):
    r = range(3) if c else range(10)
    reveal_type(r)  # revealed: range[LiteralRange[0, 10]]
    for i in r:
        reveal_type(i)  # revealed: LiteralRange[0, 10]
    reveal_type(2 in r)  # revealed: Literal[True]
    reveal_type(5 in r)  # revealed: bool
    reveal_type(len(r))  # revealed: LiteralRange[3, 11]
```

### Promotion

The values iterating yields are promotable, as int literals in a display are, and a range object
promotes to `range[int]`, forgetting what the call knew as a literal forgets its value:

```py
reveal_type([i for i in range(10)])  # revealed: list[int]
reveal_type([range(3)])  # revealed: list[range[int]]
```

### A growing argument in a loop

A range argument that grows in a loop is widened like any other range, so the loop reaches a fixed
point:

```py
def cond() -> bool:
    return True

n = 0
r = range(n)
while cond():
    n += 1
    r = range(n)
for i in r:
    reveal_type(i)  # revealed: LiteralRange[0, None]
```

### Calls that stay a plain `range`

A call with a starred or keyword argument is a plain `range`:

```py
def f(args: tuple[int, int]):
    for i in range(*args):
        reveal_type(i)  # revealed: int
    for i in range(10, **{}):
        reveal_type(i)  # revealed: int
```

## Narrowing

### Ordering comparisons

`<`, `<=`, `>` and `>=` narrow an int literal or a range to the values that can satisfy the
comparison:

```py
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 100]):
    if x > 9:
        reveal_type(x)  # revealed: LiteralRange[10, 100]
    else:
        reveal_type(x)  # revealed: LiteralRange[0, 10]
    if x >= 10:
        reveal_type(x)  # revealed: LiteralRange[10, 100]
    if x < 10:
        reveal_type(x)  # revealed: LiteralRange[0, 10]
    else:
        reveal_type(x)  # revealed: LiteralRange[10, 100]
    if x <= 9:
        reveal_type(x)  # revealed: LiteralRange[0, 10]
```

The operand being narrowed can be on either side:

```py
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 100]):
    if 9 < x:
        reveal_type(x)  # revealed: LiteralRange[10, 100]
    if 10 <= x:
        reveal_type(x)  # revealed: LiteralRange[10, 100]
    if 10 > x:
        reveal_type(x)  # revealed: LiteralRange[0, 10]
    if 9 >= x:
        reveal_type(x)  # revealed: LiteralRange[0, 10]
```

A bool literal on the other side counts as its value:

```py
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 100]):
    if x > True:
        reveal_type(x)  # revealed: LiteralRange[2, 100]
    if x >= True:
        reveal_type(x)  # revealed: LiteralRange[1, 100]
    if x < True:
        reveal_type(x)  # revealed: Literal[0]
    if x <= True:
        reveal_type(x)  # revealed: LiteralRange[0, 2]
    if True < x:
        reveal_type(x)  # revealed: LiteralRange[2, 100]
    if True <= x:
        reveal_type(x)  # revealed: LiteralRange[1, 100]
    if True > x:
        reveal_type(x)  # revealed: Literal[0]
    if False >= x:
        reveal_type(x)  # revealed: Literal[0]
```

Against a range, a branch keeps the values that satisfy the comparison for *some* value of it. In
`x > y`, the true branch has `x > min(y)` and the false branch `x <= max(y)`:

```py
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 100], y: LiteralRange[10, 20]):
    if x > y:
        reveal_type(x)  # revealed: LiteralRange[11, 100]
    else:
        reveal_type(x)  # revealed: LiteralRange[0, 20]
    if x < y:
        reveal_type(x)  # revealed: LiteralRange[0, 19]
    else:
        reveal_type(x)  # revealed: LiteralRange[10, 100]
    if x >= y:
        reveal_type(x)  # revealed: LiteralRange[10, 100]
    if x <= y:
        reveal_type(x)  # revealed: LiteralRange[0, 20]
    if y < x:
        reveal_type(x)  # revealed: LiteralRange[11, 100]
    if y <= x:
        reveal_type(x)  # revealed: LiteralRange[10, 100]
    if y > x:
        reveal_type(x)  # revealed: LiteralRange[0, 19]
    if y >= x:
        reveal_type(x)  # revealed: LiteralRange[0, 20]
```

The other operand is narrowed too, by the comparison read the other way round:

```py
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 100], y: LiteralRange[10, 20]):
    if x > y:
        reveal_type(y)  # revealed: LiteralRange[10, 20]
    if x < y:
        reveal_type(y)  # revealed: LiteralRange[10, 20]
    if y < 15:
        reveal_type(y)  # revealed: LiteralRange[10, 15]
    if 15 < y:
        reveal_type(y)  # revealed: LiteralRange[16, 20]
```

A union of int literals is narrowed member by member:

```py
from typing import Literal

def f(x: Literal[1, 5, 10]):
    if x > 3:
        reveal_type(x)  # revealed: Literal[5, 10]
    else:
        reveal_type(x)  # revealed: Literal[1]
```

An open end bounds nothing, so a comparison with it narrows only from the other end:

```py
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 100], y: LiteralRange[50, None]):
    if x < y:
        reveal_type(x)  # revealed: LiteralRange[0, 100]
    if x > y:
        reveal_type(x)  # revealed: LiteralRange[51, 100]
```

A bool literal is kept when its value satisfies the comparison, and dropped otherwise:

```py
def f(x: bool):
    if x > 0:
        reveal_type(x)  # revealed: Literal[True]
    else:
        reveal_type(x)  # revealed: Literal[False]
    if x < 5:
        reveal_type(x)  # revealed: bool
```

### `int`

An `int` may hold a value that is not an exact int: an instance of a subclass, which may override
the comparison, or `True`. Only the exact ints that cannot satisfy the comparison are removed from
it, which is sound whatever a subclass does. Both branches are narrowed the same way, so after the
`if` the type joins back up to `int`:

```py
def f(x: int):
    if x > 9:
        reveal_type(x)  # revealed: int & ~LiteralRange[None, 10]
    else:
        reveal_type(x)  # revealed: int & ~LiteralRange[10, None]
    reveal_type(x)  # revealed: int
```

A type variable bound to `int` is narrowed as `int` is:

```py
from typing import TypeVar

T = TypeVar("T", bound=int)

def f(x: T) -> T:
    if x > 9:
        reveal_type(x)  # revealed: T@f & ~LiteralRange[None, 10]
    return x
```

`float` in an annotation is `int | float`, and its `int` is narrowed:

```py
def f(x: float):
    if x > 9:
        reveal_type(x)  # revealed: (int & ~LiteralRange[None, 10]) | float
```

### `final int`

`final int` admits a value typed `int`, so it is narrowed as `int` is:

```by
def f(x: final int):
    if x > 9:
        reveal_type(x)  # revealed: final int & not LiteralRange[None, 10]
```

### Subclasses of `int`

A subclass of `int` is left alone. An `IntEnum` member compares as its value, but is not an int
literal, so it is not narrowed either:

```py
from enum import IntEnum

class Color(IntEnum):
    RED = 1
    BLUE = 20

class MyInt(int): ...

def f(x: MyInt, c: Color):
    if x > 9:
        reveal_type(x)  # revealed: MyInt
    if c > 9:
        reveal_type(c)  # revealed: Color
```

### Chained comparisons

A chained comparison narrows by each of its comparisons:

```py
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[-100, 100], n: int):
    if 0 <= x < 10:
        reveal_type(x)  # revealed: LiteralRange[0, 10]
    if 0 <= n < 10:
        reveal_type(n)  # revealed: int & ~LiteralRange[10, None] & ~LiteralRange[None, 0]
```

### Several bindings

Each binding reaching the comparison is narrowed on its own type, so the binding of `5` is ruled out
while the `Any` is left alone:

```py
from typing import Any

def f(a: Any, c: bool):
    if c:
        x = a
    else:
        x = 5
    if x > 9:
        reveal_type(x)  # revealed: Any
```

### A comparison that rebinds its operand

An ordering comparison constrains the value it read, so a later binding in the same comparison is
not narrowed by it:

```py
def f(x: int):
    if x < (x := 100):
        reveal_type(x)  # revealed: Literal[100]
    else:
        reveal_type(x)  # revealed: Literal[100]
```

Nor does a comparison narrow a binding a later operand of `and` makes. Below, `x > 3` says nothing
about the `x` the walrus binds, which is below 0 at runtime when `f(5)` runs the body:

```py
def f(x: int):
    if x > 3 and (x := x - 10) < 0:
        reveal_type(x)  # revealed: int & ~LiteralRange[0, None]

def g(x: int):
    if (y := x) > 5 and (y := 0) == 0:
        reveal_type(y)  # revealed: Literal[0]
```

### Equality

`==` and `!=` against an int literal narrow a range:

```py
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 10]):
    if x == 3:
        reveal_type(x)  # revealed: Literal[3]
    else:
        reveal_type(x)  # revealed: LiteralRange[0, 3] | LiteralRange[4, 10]
    if x != 3:
        reveal_type(x)  # revealed: LiteralRange[0, 3] | LiteralRange[4, 10]
    else:
        reveal_type(x)  # revealed: Literal[3]
```

Against a range, the true branch of `==` keeps the shared values. The false branch rules nothing
out: `x` may still be 3, when `y` was 5:

```py
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 100], y: LiteralRange[0, 10], n: int):
    if x == y:
        reveal_type(x)  # revealed: LiteralRange[0, 10]
    else:
        reveal_type(x)  # revealed: LiteralRange[0, 100]
    if x != y:
        reveal_type(x)  # revealed: LiteralRange[0, 100]
    if n != y:
        reveal_type(n)  # revealed: int
```

A range equals the bools whose value it holds:

```py
from _basedpython_extensions import LiteralRange

def f(x: bool, y: LiteralRange[1, 10]):
    if x == y:
        reveal_type(x)  # revealed: Literal[True]
```

`not in` rules out only what equals one value:

```py
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 10], y: LiteralRange[0, 5]):
    if x not in (y,):
        reveal_type(x)  # revealed: LiteralRange[0, 10]
    if x not in (3,):
        reveal_type(x)  # revealed: LiteralRange[0, 3] | LiteralRange[4, 10]
```

### Membership in a `range`

`in range(...)` compares against the values iterating the range yields:

```py
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 100], b: bool):
    if x in range(11):
        reveal_type(x)  # revealed: LiteralRange[0, 11]
    if b in range(2):
        reveal_type(b)  # revealed: bool
    if b in range(1, 5):
        reveal_type(b)  # revealed: Literal[True]
```

An `int` follows the equality rules, as it does for `x in (1, 2)`: by default, equality narrowing
does not add the bools that compare equal to 0 and 1:

```py
def f(n: int):
    if n in range(11):
        reveal_type(n)  # revealed: LiteralRange[0, 11]
```

`not in` narrows only by a container whose elements are known one by one, which a range's are not,
so it rules nothing out:

```py
from _basedpython_extensions import LiteralRange

def f(x: LiteralRange[0, 100]):
    if x not in range(11):
        reveal_type(x)  # revealed: LiteralRange[0, 100]
```

### In a loop

A loop whose comparison bound grows puts a growing range under a negation: `n < i` narrows `n` to
`int & ~LiteralRange[k, None]`, where `k` is the largest value of `i` so far. The loop still reaches
a fixed point, and the result holds every value `x` can have:

```py
def cond() -> bool:
    return True

def f(n: int):
    i = 0
    x = 0
    while cond():
        i += 1
        if n < i:
            x = n
    reveal_type(x)  # revealed: int
```

A loop that resets its counter past a bound keeps that bound, since the counter only carries on when
it is at most 100:

```py
def cond() -> bool:
    return True

x = 0
while cond():
    x += 1
    if x > 100:
        x = 0
reveal_type(x)  # revealed: LiteralRange[0, 101]
```
