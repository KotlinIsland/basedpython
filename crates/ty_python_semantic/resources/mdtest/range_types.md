# Integer range types

`Range[start, stop]` from `ty_extensions` is the set of exact `int` values `v` with
`start <= v < stop`. An end written `None` is open.

## Spelling a range

### Display

The bounds read as `range()`'s own arguments, and the display spells them the same way:

```py
from ty_extensions import Range

def f(
    a: Range[3, 10],
    b: Range[10, None],
    c: Range[None, 0],
    d: Range[None, None],
    e: Range[-5, -1],
):
    reveal_type(a)  # revealed: Range[3, 10]
    reveal_type(b)  # revealed: Range[10, None]
    reveal_type(c)  # revealed: Range[None, 0]
    reveal_type(d)  # revealed: Range[None, None]
    reveal_type(e)  # revealed: Range[-5, -1]
```

A range of one value is that int literal:

```py
from ty_extensions import Range

def f(a: Range[5, 6], b: Range[-1, 0]):
    reveal_type(a)  # revealed: Literal[5]
    reveal_type(b)  # revealed: Literal[-1]
```

The ends are `i64`s, except that `stop` may be one past the largest, so that a range ending at the
largest `i64` has a spelling:

```py
from ty_extensions import Range

def f(
    a: Range[-9223372036854775808, 0],
    b: Range[0, 9223372036854775808],
    c: Range[9223372036854775806, 9223372036854775808],
):
    reveal_type(a)  # revealed: Range[-9223372036854775808, 0]
    reveal_type(b)  # revealed: Range[0, 9223372036854775808]
    reveal_type(c)  # revealed: Range[9223372036854775806, 9223372036854775808]
```

### In a `.by` file

The display is the same in a `.by` file, where the arguments stay values rather than becoming
literal types:

```by
from ty_extensions import Range

def f(a: Range[3, 10], b: Range[None, -1]):
    reveal_type(a)  # revealed: Range[3, 10]
    reveal_type(b)  # revealed: Range[None, -1]
```

## Invalid ranges

`Range` takes exactly two arguments:

```py
from ty_extensions import Range

# error: [invalid-type-form] "Special form `ty_extensions.Range` expected exactly 2 type arguments, got 1"
def f(a: Range[10]): ...

# error: [invalid-type-form] "Special form `ty_extensions.Range` expected exactly 2 type arguments, got 3"
def g(a: Range[0, 10, 2]): ...
```

Each argument is an int literal, with or without a `-`, or `None`:

```py
from ty_extensions import Range

N = 10

# error: [invalid-type-form] "Type arguments for `Range` must be int literals or `None`"
def f(a: Range[0, N]): ...

# error: [invalid-type-form] "Type arguments for `Range` must be int literals or `None`"
def g(a: Range[True, 10]): ...

# error: [invalid-type-form] "Type arguments for `Range` must be int literals or `None`"
def h(a: Range[0.5, 10]): ...

# error: [invalid-type-form] "Type arguments for `Range` must be int literals or `None`"
def i(a: Range[int, 10]): ...
```

An empty range would mean `Never`, which has its own spelling:

```py
from ty_extensions import Range

# error: [invalid-type-form] "A `Range` must hold at least one value; use `Never`"
def f(a: Range[5, 5]): ...

# error: [invalid-type-form] "A `Range` must hold at least one value; use `Never`"
def g(a: Range[5, 3]): ...
```

An end past `i64` has no representation:

```py
from ty_extensions import Range

# error: [invalid-type-form] "The start of a `Range` must be between `-2**63` and `2**63 - 1`"
def f(a: Range[9223372036854775808, None]): ...

# error: [invalid-type-form] "The start of a `Range` must be between `-2**63` and `2**63 - 1`"
def g(a: Range[-9223372036854775809, 0]): ...

# error: [invalid-type-form] "The stop of a `Range` must be between `-2**63` and `2**63`"
def h(a: Range[0, 9223372036854775809]): ...

# error: [invalid-type-form] "A `Range` open below must stop above `-2**63`"
def i(a: Range[None, -9223372036854775808]): ...
```

## Assignability

### Int literals and `int`

A range is a subtype of `int`, and holds the int literals between its ends:

```py
from typing import Literal
from ty_extensions import Range

def f(x: Range[0, 10]):
    a: int = x
    b: object = x
    c: Range[0, 100] = x
    d: Range[None, None] = x
    e: Range[0, 10] = 0
    g: Range[0, 10] = 9

    # error: [invalid-assignment]
    h: Range[0, 5] = x
    # error: [invalid-assignment]
    i: Range[0, 10] = 10
    # error: [invalid-assignment]
    j: Range[0, 10] = -1
    # error: [invalid-assignment]
    k: Literal[5] = x
```

### Exact values

The values are exact `int`s, so neither a `bool` nor a value typed `int` is in a range, but a range
is accepted where `final int` is:

```by
from ty_extensions import Range

def f(x: Range[0, 10], b: bool, i: int):
    # error: [invalid-assignment]
    a: Range[0, 10] = True
    # error: [invalid-assignment]
    c: Range[0, 10] = b
    # error: [invalid-assignment]
    d: Range[None, None] = i
    e: final int = x
```

### Protocols

A protocol `int` satisfies is satisfied by a range:

```py
from typing import SupportsIndex
from ty_extensions import Range

def f(x: Range[0, 10]):
    a: SupportsIndex = x
```

## Ranges and unions

### Assignability

A range is assignable to a union whose members cover it between them:

```py
from typing import Literal
from ty_extensions import Range

def f(x: Range[0, 10], y: Range[0, 3]):
    a: Range[0, 5] | Range[5, 10] = x
    b: Range[0, 4] | Literal[4] | Range[5, 10] = x
    c: Literal[0, 1, 2] = y
    d: Range[0, 2] | Literal[2] | str = y
    e: Range[5, 10] | int = x

    # error: [invalid-assignment]
    g: Range[0, 5] | Range[6, 10] = x
    # error: [invalid-assignment]
    h: Literal[0, 2] | str = y
```

A range and the union of the int literals it holds are equivalent:

```py
from typing import Literal
from ty_extensions import Range, static_assert
from ty_extensions._internal import is_equivalent_to, is_subtype_of

static_assert(is_equivalent_to(Range[0, 2], Literal[0, 1]))
static_assert(is_equivalent_to(Range[0, 10], Range[0, 5] | Range[5, 10]))
static_assert(not is_equivalent_to(Range[0, 3], Literal[0, 1]))
static_assert(is_subtype_of(Literal[0, 1], Range[0, 3]))
static_assert(not is_subtype_of(Range[0, 3], Literal[0, 1]))
```

### Merging members

A union keeps its int literals and ranges as a set of intervals. A range absorbs the int literals
inside it and keeps the others:

```py
from typing import Literal
from ty_extensions import Range

def f(a: Range[0, 10] | Literal[5, 100], b: Literal[100, 5] | Range[0, 10]):
    reveal_type(a)  # revealed: Range[0, 10] | Literal[100]
    reveal_type(b)  # revealed: Literal[100] | Range[0, 10]
```

A range is absorbed by a wider one:

```py
from ty_extensions import Range

def f(a: Range[0, 10] | Range[3, 5], b: Range[3, 5] | Range[0, 10]):
    reveal_type(a)  # revealed: Range[0, 10]
    reveal_type(b)  # revealed: Range[0, 10]
```

Members that overlap or touch merge into one range:

```py
from typing import Literal
from ty_extensions import Range

def f(
    a: Range[0, 5] | Range[3, 10],
    b: Range[0, 5] | Range[5, 9],
    c: Range[0, 5] | Literal[5],
    d: Literal[-1] | Range[0, 5],
):
    reveal_type(a)  # revealed: Range[0, 10]
    reveal_type(b)  # revealed: Range[0, 9]
    reveal_type(c)  # revealed: Range[0, 6]
    reveal_type(d)  # revealed: Range[-1, 5]
```

Two int literals do not merge with each other, only with a range, so a union of int literals is
shown as written. A range merges with a run of literals next to it:

```py
from typing import Literal
from ty_extensions import Range

def f(a: Literal[0, 1], b: Literal[3, 4] | Range[5, 9], c: Literal[0, 2] | Range[1, 3]):
    reveal_type(a)  # revealed: Literal[0, 1]
    reveal_type(b)  # revealed: Range[3, 9]
    reveal_type(c)  # revealed: Range[0, 3]
```

The members are the same whatever order the literals and ranges are written in:

```py
from typing import Literal
from ty_extensions import Range

def f(
    a: Literal[0, 1] | Range[1, 3],
    b: Literal[0] | Range[1, 3] | Literal[1],
    c: Range[1, 3] | Literal[1, 0],
    d: Literal[5] | Range[0, 3] | Literal[3, 10],
    e: Literal[5, 3, 10] | Range[0, 3],
):
    reveal_type(a)  # revealed: Range[0, 3]
    reveal_type(b)  # revealed: Range[0, 3]
    reveal_type(c)  # revealed: Range[0, 3]
    reveal_type(d)  # revealed: Literal[5, 10] | Range[0, 4]
    reveal_type(e)  # revealed: Literal[5, 10] | Range[0, 4]
```

An int literal inferred from an expression is promotable, and one inside an unpromotable range is
absorbed by it:

```py
from ty_extensions import Range

def f(r: Range[0, 10], flag: bool):
    reveal_type(r if flag else 5)  # revealed: Range[0, 10]
    reveal_type(5 if flag else r)  # revealed: Range[0, 10]
```

### `int`

`int` absorbs every int literal and range in a union:

```py
from typing import Literal
from ty_extensions import Range

def f(a: Range[0, 10] | int, b: Literal[20] | Range[0, 10] | int):
    reveal_type(a)  # revealed: int
    reveal_type(b)  # revealed: int
```

### `final int`

So does `final int`:

```by
from ty_extensions import Range

def f(a: Range[0, 10] | 20 | final int, b: final int | Range[0, 10]):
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

    reveal_type(literals_8192 if flag else 8192)  # revealed: Range[0, 8193]
    reveal_type(literals_8192 if flag else -5)  # revealed: Range[-5, 8192]
```

### Joining intersections

Two intersections with the same positive part, whose negative parts differ only in their int
literals and ranges, join into one that leaves out only the values both leave out:

```py
from typing import Literal
from ty_extensions import Intersection, Not, Range

def f(
    a: Intersection[int, Not[Range[None, 10]]] | Intersection[int, Not[Range[10, None]]],
    b: Intersection[int, Not[Range[0, 10]]] | Intersection[int, Not[Range[5, 15]]],
    c: Intersection[int, Not[Literal[5]]] | Intersection[int, Not[Range[0, 3]]],
    d: Intersection[int, Not[Range[0, 10]], Not[Literal[20]]] | Intersection[int, Not[Range[5, 15]]],
):
    reveal_type(a)  # revealed: int
    reveal_type(b)  # revealed: int & ~Range[5, 10]
    reveal_type(c)  # revealed: int
    reveal_type(d)  # revealed: int & ~Range[5, 10]
```

The joined intersection can absorb other members of the union:

```py
from ty_extensions import Intersection, Not, Range

def f(
    a: Range[0, 5] | Intersection[int, Not[Range[None, 10]]] | Intersection[int, Not[Range[10, None]]],
):
    reveal_type(a)  # revealed: int
```

## Disjointness

```py
from typing import Literal
from typing_extensions import LiteralString
from ty_extensions import Range, static_assert
from ty_extensions._internal import is_disjoint_from

static_assert(is_disjoint_from(Range[0, 10], Literal[10]))
static_assert(is_disjoint_from(Range[0, 10], Literal[-1]))
static_assert(not is_disjoint_from(Range[0, 10], Literal[5]))

static_assert(is_disjoint_from(Range[0, 10], Range[10, 20]))
static_assert(not is_disjoint_from(Range[0, 10], Range[9, 20]))
static_assert(not is_disjoint_from(Range[None, None], Range[9, 20]))

static_assert(is_disjoint_from(Range[0, 10], Literal[True]))
static_assert(is_disjoint_from(Range[0, 10], Literal[False]))
static_assert(is_disjoint_from(Range[0, 10], bool))
static_assert(is_disjoint_from(Range[0, 10], str))
static_assert(is_disjoint_from(Range[0, 10], Literal["a"]))
static_assert(is_disjoint_from(Range[0, 10], LiteralString))

static_assert(not is_disjoint_from(Range[0, 10], int))
static_assert(not is_disjoint_from(Range[0, 10], object))
```

## Intersections

### Ranges and int literals

The overlap of two ranges is a range, an int literal or `Never`:

```py
from typing import Literal
from ty_extensions import Intersection, Range

def f(
    a: Intersection[Range[0, 10], Range[5, 20]],
    b: Intersection[Range[0, 10], Range[9, 20]],
    c: Intersection[Range[0, 10], Range[10, 20]],
    d: Intersection[Range[0, 10], Range[2, 4]],
    e: Intersection[Range[None, 10], Range[0, None]],
):
    reveal_type(a)  # revealed: Range[5, 10]
    reveal_type(b)  # revealed: Literal[9]
    reveal_type(c)  # revealed: Never
    reveal_type(d)  # revealed: Range[2, 4]
    reveal_type(e)  # revealed: Range[0, 10]
```

A range and an int literal intersect to the literal or `Never`, a range and `int` to the range, and
a range and a `bool` literal to `Never`:

```py
from typing import Literal
from ty_extensions import Intersection, Range

def f(
    a: Intersection[Range[0, 10], Literal[5]],
    b: Intersection[Range[0, 10], Literal[10]],
    c: Intersection[Range[0, 10], int],
    d: Intersection[Range[0, 10], Literal[True]],
    e: Intersection[Range[0, 10], bool],
):
    reveal_type(a)  # revealed: Literal[5]
    reveal_type(b)  # revealed: Never
    reveal_type(c)  # revealed: Range[0, 10]
    reveal_type(d)  # revealed: Never
    reveal_type(e)  # revealed: Never
```

### `final int`

```by
from ty_extensions import Intersection, Range

def f(a: Intersection[Range[0, 10], final int]):
    reveal_type(a)  # revealed: Range[0, 10]
```

### Negation

A negated int literal or range cuts its values out of a range, leaving at most two pieces:

```py
from typing import Literal
from ty_extensions import Intersection, Not, Range

def f(
    a: Intersection[Range[0, 10], Not[Literal[5]]],
    b: Intersection[Range[0, 10], Not[Literal[0]]],
    c: Intersection[Range[0, 10], Not[Literal[20]]],
    d: Intersection[Range[0, 10], Not[Range[3, 5]]],
    e: Intersection[Range[0, 10], Not[Range[5, None]]],
    g: Intersection[Range[0, 10], Not[Range[None, None]]],
    h: Intersection[Range[0, 2], Not[Literal[0]]],
    i: Intersection[Range[0, 10], Not[Literal[3]], Not[Literal[7]]],
):
    reveal_type(a)  # revealed: Range[0, 5] | Range[6, 10]
    reveal_type(b)  # revealed: Range[1, 10]
    reveal_type(c)  # revealed: Range[0, 10]
    reveal_type(d)  # revealed: Range[0, 3] | Range[5, 10]
    reveal_type(e)  # revealed: Range[0, 5]
    reveal_type(g)  # revealed: Never
    reveal_type(h)  # revealed: Literal[1]
    reveal_type(i)  # revealed: Range[0, 3] | Range[4, 7] | Range[8, 10]
```

An int literal and a negated range intersect to the literal or `Never`:

```py
from typing import Literal
from ty_extensions import Intersection, Not, Range

def f(
    a: Intersection[Literal[5], Not[Range[0, 10]]],
    b: Intersection[Literal[15], Not[Range[0, 10]]],
):
    reveal_type(a)  # revealed: Never
    reveal_type(b)  # revealed: Literal[15]
```

`int` without a range is the exact ints outside it together with every instance of a subclass of
`int`, which no range describes, so it stays as written:

```py
from ty_extensions import Intersection, Not, Range

def f(a: Intersection[int, Not[Range[0, 10]]]):
    reveal_type(a)  # revealed: int & ~Range[0, 10]
```

### `AlwaysTruthy` and `AlwaysFalsy`

0 is the only falsy int, so a range's truthy values are the range without 0, and its falsy values
are `Literal[0]` or none:

```py
from ty_extensions import AlwaysFalsy, AlwaysTruthy, Intersection, Not, Range

def f(
    a: Intersection[Range[0, 10], AlwaysTruthy],
    b: Intersection[Range[-5, 5], AlwaysTruthy],
    c: Intersection[Range[0, 10], AlwaysFalsy],
    d: Intersection[Range[1, 10], AlwaysFalsy],
    e: Intersection[Range[-5, 5], Not[AlwaysFalsy]],
    g: Intersection[Range[-5, 5], Not[AlwaysTruthy]],
):
    reveal_type(a)  # revealed: Range[1, 10]
    reveal_type(b)  # revealed: Range[-5, 0] | Range[1, 5]
    reveal_type(c)  # revealed: Literal[0]
    reveal_type(d)  # revealed: Never
    reveal_type(e)  # revealed: Range[-5, 0] | Range[1, 5]
    reveal_type(g)  # revealed: Literal[0]
```

## Truthiness

A range is always truthy when 0 is outside it:

```py
from ty_extensions import Range

def f(a: Range[1, 10], b: Range[None, 0], c: Range[0, 10]):
    reveal_type(bool(a))  # revealed: Literal[True]
    reveal_type(bool(b))  # revealed: Literal[True]
    reveal_type(bool(c))  # revealed: bool
```

So a truthiness check narrows a range to its truthy and falsy values:

```py
from ty_extensions import Range

def f(x: Range[0, 10]):
    if x:
        reveal_type(x)  # revealed: Range[1, 10]
    else:
        reveal_type(x)  # revealed: Literal[0]
```

## Promotion

A range promotes to `int` wherever an int literal does. A range written in an annotation is not
promoted, as an int literal written in one is not:

```py
from typing import Literal
from ty_extensions import Range

def f(x: Range[0, 10], y: Literal[5]):
    reveal_type([x])  # revealed: list[Range[0, 10]]
    reveal_type([y])  # revealed: list[Literal[5]]
```

## Templates

A range in a template hole holds the decimal spellings of the ints inside it, so a template whose
hole is `int` is wider:

```by
from ty_extensions import Range

def f(a: f"v{Range[0, 10]}", b: f"v{int}", c: f"v{Range[0, 100]}"):
    d: f"v{int}" = a
    e: f"v{Range[0, 100]}" = a
    # error: [invalid-assignment]
    g: f"v{Range[0, 10]}" = b
    # error: [invalid-assignment]
    h: f"v{Range[0, 10]}" = c

i: f"v{Range[0, 10]}" = "v5"
# error: [invalid-assignment]
j: f"v{Range[0, 10]}" = "v50"
# error: [invalid-assignment]
k: f"v{Range[0, 10]}" = "v-1"
```

## Checked casts

A range target is checked at runtime by the value's class and its ends, so it needs no
`erased-cast-argument`:

```by
from ty_extensions import Range

def f(a: object):
    b = a cast! Range[0, 10]
    reveal_type(b)  # revealed: Range[0, 10]
    c = a cast? Range[None, 0]
    reveal_type(c)  # revealed: Range[None, 0] | None
```
