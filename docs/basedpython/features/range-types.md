# integer range types

ty keeps track of the bounds of an `int`. iterating a `range(...)`, arithmetic
and narrowing by a comparison each give a range of exact ints rather than a
plain `int`:

```py
for i in range(3, 10):
    reveal_type(i)      # LiteralRange[3, 10]
    reveal_type(i + 1)  # LiteralRange[4, 11]

reveal_type(11 in range(11))  # Literal[False]
```

`LiteralRange[3, 10]` is every int from 3 up to 9, half-open like `range(3, 10)`. `11`
lies outside every value `range(11)` yields, so the membership test is known to
be false

this is an enhancement with no new syntax. it applies to `.py` files as well as
`.by`

## the `LiteralRange` special form

a range can be written in an annotation. `LiteralRange` comes from `ty_extensions`, and
takes a `start` and a `stop`, read as `range()`'s own arguments:

```py
from ty_extensions import LiteralRange

def f(
    a: LiteralRange[3, 10],      # 3 to 9
    b: LiteralRange[10, None],   # 10 and up
    c: LiteralRange[None, 0],    # every negative int
    d: LiteralRange[None, None], # every exact int
): ...
```

`ty_extensions` exists only for the type checker, and python cannot import it.
a `.by` file imports it as written. in a `.py` file the import goes under
`if TYPE_CHECKING:`, and an annotation using it is then a string, or follows
`from __future__ import annotations`:

```py
from __future__ import annotations

from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from ty_extensions import LiteralRange

def f(a: LiteralRange[3, 10]): ...
```

`None` marks an open end, so `LiteralRange[0, None]` reads as "a non-negative int". a
range of one value is that value's literal, so `LiteralRange[5, 6]` is `Literal[5]`

each argument is an int literal, with or without a `-`, or `None`. anything
else is an `invalid-type-form`:

```py
N = 10

def f(
    a: LiteralRange[10],         # error: exactly two arguments
    b: LiteralRange[0, 10, 2],   # error: exactly two arguments
    c: LiteralRange[0, N],       # error: an int literal or `None`
    d: LiteralRange[True, 10],   # error: an int literal or `None`
    e: LiteralRange[5, 5],       # error: an empty range, use `Never`
): ...
```

the ends must fit in a signed 64-bit integer, except that `stop` may be one past
the largest, so that a range ending at `2**63 - 1` has a spelling. an open end
has no limit

in a `.by` file `LiteralRange[3, 10]` is spelled and displayed the same way: its
arguments are values, as a `Literal`'s are, and
[literal type promotion](literal-types.md) leaves them alone

## how a range relates to other types

a range is a set of exact `int` values. it is a subtype of `int`, and holds the
int literals between its ends:

```py
from typing import Literal, SupportsIndex
from ty_extensions import LiteralRange

def f(x: LiteralRange[0, 10]):
    a: int = x                    # ok
    b: SupportsIndex = x          # ok
    c: LiteralRange[0, 100] = x   # ok: a wider range
    d: LiteralRange[0, 10] = 9    # ok

    e: LiteralRange[0, 5] = x     # error
    g: LiteralRange[0, 10] = 10   # error: the stop is not included
    h: Literal[5] = x             # error
```

a range and the int literals it holds are the same set written two ways, so
`LiteralRange[0, 2]` is equivalent to `Literal[0, 1]`, and `LiteralRange[0, 10]` to
`LiteralRange[0, 5] | LiteralRange[5, 10]`. a range is assignable to a union whose members
cover it between them

the values are exact ints, as a `Literal[1]` is. neither `True` nor an instance
of a subclass of `int` is in a range, which matches `Literal`, where
`Literal[1]` and `Literal[True]` are distinct, disjoint types. for the same
reason a value typed `int` is not assignable to a range, even `LiteralRange[None, None]`:
it may hold a subclass instance. a range is accepted where
[`final int`](type-modifiers.md) is:

```by
from ty_extensions import LiteralRange

def f(x: LiteralRange[0, 10], b: bool, i: int):
    a: LiteralRange[0, 10] = True         # error
    c: LiteralRange[0, 10] = b            # error
    d: LiteralRange[None, None] = i       # error
    e: final int = x                      # ok
```

### unions

a union keeps its int literals and ranges as a set of intervals. members that
overlap or touch merge, and a range absorbs the literals inside it:

```py
from typing import Literal
from ty_extensions import LiteralRange

def f(
    a: LiteralRange[0, 5] | LiteralRange[5, 9],   # LiteralRange[0, 9]
    b: LiteralRange[0, 10] | Literal[5, 100],     # LiteralRange[0, 10] | Literal[100]
    c: Literal[0, 1],                             # Literal[0, 1]
    d: LiteralRange[0, 10] | int,                 # int
): ...
```

two literals on their own do not merge, so a union of literals is shown as
written. `int` absorbs every literal and range

a union holds at most 8192 int literals and ranges. past that, they widen to the
one range spanning all of them, which still holds every value they held

### truthiness

0 is the only falsy int, so a range without 0 is always truthy, and a truthiness
check narrows a range:

```py
from ty_extensions import LiteralRange

def f(x: LiteralRange[0, 10]):
    if x:
        reveal_type(x)  # LiteralRange[1, 10]
    else:
        reveal_type(x)  # Literal[0]
```

### intersections

an int literal or range removed from a range cuts its values out, leaving at
most two pieces. removing a range from `int` stays as written, as
`int & ~LiteralRange[0, 10]`: that is the exact ints outside the range together with
every instance of a subclass of `int`, which no range describes. this is the
type [narrowing](#narrowing) gives a plain `int`

## arithmetic

an operation between a range and an int literal, a bool literal or another range
gives a range holding every value the operation can produce:

```py
from ty_extensions import LiteralRange

def f(a: LiteralRange[0, 10], b: LiteralRange[-5, 5], n: LiteralRange[0, None]):
    reveal_type(a + 1)   # LiteralRange[1, 11]
    reveal_type(a - b)   # LiteralRange[-4, 15]
    reveal_type(a * 2)   # LiteralRange[0, 19]
    reveal_type(a // 2)  # LiteralRange[0, 5]
    reveal_type(a % 3)   # LiteralRange[0, 3]
    reveal_type(-a)      # LiteralRange[-9, 1]
    reveal_type(n + 1)   # LiteralRange[1, None]
```

`+`, `-`, `*`, `//`, `%` and the unary `-`, `+` and `~` are folded. a bool
counts as its value, so `a + True` is `LiteralRange[1, 11]`. an end that passes the
64-bit limit opens, since the true value lies past it

the two operands are treated as independent, so `a - a` is `LiteralRange[-9, 10]`, not
`Literal[0]`

a divisor that may be 0 gives `int`, as dividing by 0 raises, and a divisor that
can only be 0 is reported as `division-by-zero`:

```py
from ty_extensions import LiteralRange

def f(a: LiteralRange[0, 10], z: LiteralRange[-1, 2]):
    reveal_type(a // z)  # int
    a // 0               # error: [division-by-zero]
```

`**`, `/`, the bitwise operators and the shifts are not folded, and go through
`int` as they always have: `a ** 2` is `int`

in a `.by` file the same operations work in a type position, as
[symbolic operations in types](symbolic-type-ops.md):

```by
from ty_extensions import LiteralRange

def f(a: LiteralRange[0, 10] + 1, b: -LiteralRange[0, 10]):
    reveal_type(a)  # LiteralRange[1, 11]
    reveal_type(b)  # LiteralRange[-9, 1]
```

## comparisons

a comparison between a range and an int literal, a bool literal or another range
is `Literal[True]` when every pair of values compares true, `Literal[False]` when
none does, and `bool` otherwise:

```py
from ty_extensions import LiteralRange

def f(a: LiteralRange[0, 10], b: LiteralRange[10, 20], c: LiteralRange[5, 15]):
    reveal_type(a < 10)   # Literal[True]
    reveal_type(a > 9)    # Literal[False]
    reveal_type(a > 5)    # bool
    reveal_type(a < b)    # Literal[True]
    reveal_type(a < c)    # bool
    reveal_type(a == 20)  # Literal[False]
    reveal_type(a == 5)   # bool
```

a comparison with anything else, such as a float or an `int`, is `bool` as
before

## `range` objects

a `range(...)` call remembers what it knew about each argument, so the object it
makes can answer questions about the values it yields

### a `range` of its values

`range` is generic in the type of its elements, and a call is the `range` of the
values it yields:

```py
from collections.abc import Iterable
from ty_extensions import LiteralRange

def first[T](xs: Iterable[T]) -> T: ...

reveal_type(range(10))         # range[LiteralRange[0, 10]]
reveal_type(first(range(10)))  # LiteralRange[0, 10]
reveal_type(range(10)[3])      # LiteralRange[0, 10]

digits: Iterable[LiteralRange[0, 10]] = range(10)  # ok
```

`range` written as a type is `range[int]`, every range, and a type argument
narrows it to the ranges whose values it holds:

```py
from ty_extensions import LiteralRange

def f(digits: range[LiteralRange[0, 10]]): ...

f(range(10))  # ok
f(range(11))  # error: invalid-argument-type
```

only a call of `range` itself is given its values. a range built through
anything else that evaluates to the class, such as `type(r)(10)`, is a
`range[int]`

`range` cannot be subscripted at runtime. in a `.by` file, `range[...]` is
written so that it evaluates, and `x is range`, `x is range[int]` and
`x cast! range` are checked with `isinstance`, since every range is a
`range[int]`. `x is range[LiteralRange[0, 3]]` cannot be checked at runtime and
is reported. in a `.py` file, a `range[...]` that python evaluates raises
`TypeError`, and the checker does not report it, so write it in a quoted
annotation or under `from __future__ import annotations`

### iterating

iterating gives the range of values the object can yield:

```py
for i in range(10):
    reveal_type(i)  # LiteralRange[0, 10]

for i in range(10, 0, -1):
    reveal_type(i)  # LiteralRange[1, 11]
```

an argument whose type is a range or a union of int literals contributes every
value it holds, and an argument whose values are unknown opens only the end it
bounds, since a range always yields exact ints:

```py
from ty_extensions import LiteralRange

def f(n: int, stop: LiteralRange[0, 5], xs: list[str]):
    for i in range(stop):
        reveal_type(i)  # LiteralRange[0, 4]
    for i in range(n):
        reveal_type(i)  # LiteralRange[0, None]
    for i in range(len(xs)):
        reveal_type(i)  # LiteralRange[0, None]
```

a range known to be empty yields nothing, and one known to be non-empty runs the
body of a `for` loop at least once:

```py
from ty_extensions import LiteralRange

reveal_type([*range(5, 0)])  # list[Never]

def f(n: LiteralRange[1, 5]):
    for i in range(n):
        x = i
    reveal_type(x)  # LiteralRange[0, 4], with no possibly-unresolved-reference
```

this holds only for a `range(...)` call written in the `for` statement itself.
a range object stored in a variable first still yields the same values, but the
loop may run no times as far as the checker knows:

```py
r = range(3)
for i in r:
    y = i
reveal_type(y)  # LiteralRange[0, 3], and possibly-unresolved-reference
```

### `in`

`in` with an int literal, a bool literal or a range is answered by arithmetic. it
is `Literal[True]` when the value lies in every range the arguments allow, and
`Literal[False]` when it lies in none:

```py
from ty_extensions import LiteralRange

reveal_type(10 in range(11))       # Literal[True]
reveal_type(11 in range(11))       # Literal[False]
reveal_type(True in range(2))      # Literal[True]

def f(n: int, inside: LiteralRange[0, 5]):
    reveal_type(inside in range(10))  # Literal[True]
    reveal_type(5 in range(n))        # bool
    reveal_type(-1 in range(n))       # Literal[False]
```

`range.__contains__` compares anything other than an exact int or bool with each
element by `==`, so `1.0 in range(3)` is true. such a value keeps the `bool` it
always had

### `len`

`len()` gives the length, or the range of every length the arguments allow:

```py
from ty_extensions import LiteralRange

def f(n: int, stop: LiteralRange[0, 5]):
    reveal_type(len(range(10)))       # Literal[10]
    reveal_type(len(range(1, 10, 2))) # Literal[5]
    reveal_type(len(range(stop)))     # LiteralRange[0, 5]
    reveal_type(len(range(n)))        # LiteralRange[0, None]
```

`len()` raises `OverflowError` for a length past `sys.maxsize`, which is
`2**31 - 1` on some platforms, so a longer length is `int` rather than a literal

### steps

a range type has no step, so iterating a stepped range gives every value between
its ends, gaps included. `in` does use the step when `start` and `step` are
literals, and `len(range(1, 10, 2))` is `Literal[5]`:

```py
for i in range(0, 10, 2):
    reveal_type(i)  # LiteralRange[0, 10]

reveal_type(4 in range(0, 10, 2))  # Literal[True]
reveal_type(3 in range(0, 10, 2))  # Literal[False]
```

a step of 0 raises, so a call whose step can only be 0 is a plain `range`, and
iterates as `int`. so is a call with a starred or keyword argument

### joining

two range objects that meet, as in `r = range(3) if c else range(10)`, join into
one that allows the arguments of both. it iterates as `LiteralRange[0, 10]`, `2 in r` is
`Literal[True]`, `5 in r` is `bool`, and `len(r)` is `LiteralRange[3, 11]`

## narrowing

### ordering comparisons

`<`, `<=`, `>` and `>=` against an int literal, a bool literal or a range narrow
an int literal or a range to the values that can satisfy the comparison:

```py
from ty_extensions import LiteralRange

def f(x: LiteralRange[0, 100]):
    if x > 9:
        reveal_type(x)  # LiteralRange[10, 100]
    else:
        reveal_type(x)  # LiteralRange[0, 10]
    if 0 <= x < 10:
        reveal_type(x)  # LiteralRange[0, 10]
```

against a range, a branch keeps the values that satisfy the comparison for
*some* value of it. in `x > y`, the true branch has `x > min(y)` and the false
branch `x <= max(y)`:

```py
from ty_extensions import LiteralRange

def f(x: LiteralRange[0, 100], y: LiteralRange[10, 20]):
    if x > y:
        reveal_type(x)  # LiteralRange[11, 100]
    else:
        reveal_type(x)  # LiteralRange[0, 20]
```

a bool literal is kept when its value satisfies the comparison and dropped
otherwise, so `x: bool` under `x > 0` is `Literal[True]`

### plain `int`

a value typed `int` narrows differently:

```py
def f(x: int):
    if x > 9:
        reveal_type(x)  # int & ~LiteralRange[None, 10]
    else:
        reveal_type(x)  # int & ~LiteralRange[10, None]
    reveal_type(x)      # int
```

an `int` may be an instance of a subclass, and a subclass may override the
comparison:

```py
class Always(int):
    def __gt__(self, other: object) -> bool:
        return True

Always(0) > 9   # True
```

so `x > 9` does not prove `x` is at least 10. what it does prove is that `x` is
not an exact int below 10, since none of those is greater than 9, so the true
branch removes them, and the false branch removes the exact ints from 10 up.
both branches keep every subclass instance, and after the `if` they join back up
to `int`. a type variable bound to `int` narrows the same way, as does
`final int`, which admits a value typed `int`

the narrowing lasts as long as the branches stay apart. clamping a value keeps
the bound:

```py
def f(x: int):
    if x > 50:
        x = 50
    reveal_type(x)  # int & ~LiteralRange[51, None]
```

an instance of a subclass of `int`, such as an `IntEnum` member, holds no exact
ints at all, so it is left alone

### equality

`==` and `!=` against an int literal narrow a range:

```py
from ty_extensions import LiteralRange

def f(x: LiteralRange[0, 10]):
    if x == 3:
        reveal_type(x)  # Literal[3]
    else:
        reveal_type(x)  # LiteralRange[0, 3] | LiteralRange[4, 10]
```

against a range, the true branch of `==` keeps the values the two share. the
false branch rules nothing out: `x` may still be 3, when `y` was 5:

```py
from ty_extensions import LiteralRange

def f(x: LiteralRange[0, 100], y: LiteralRange[0, 10]):
    if x == y:
        reveal_type(x)  # LiteralRange[0, 10]
    else:
        reveal_type(x)  # LiteralRange[0, 100]
```

### `in range(...)`

`in range(...)` narrows by equality with the values the range yields, as
`x in [1, 2]` narrows by equality with `1` and `2`:

```py
from ty_extensions import LiteralRange

def f(x: LiteralRange[0, 100], b: bool, n: int):
    if x in range(11):
        reveal_type(x)  # LiteralRange[0, 11]
    if b in range(1, 5):
        reveal_type(b)  # Literal[True]
    if n in range(11):
        reveal_type(n)  # LiteralRange[0, 11]
```

narrowing `n`, a plain `int`, rests on the assumption that a value equal to an
int literal is that literal, which an `int` subclass overriding `__eq__` can
break. with `analysis.strict-equality-semantics` on, ty drops that assumption,
and `n in range(11)` leaves `n` an `int`. a range holds only exact ints, so `x`
is narrowed either way

`not in range(...)` does not narrow

## loops

a loop that keeps changing an int still reaches an answer. after a few rounds, a
range end that is still moving opens, so a counter is a non-negative int:

```py
i = 0
while keep_going():
    i += 1
    reveal_type(i)  # LiteralRange[1, None]
reveal_type(i)      # LiteralRange[0, None]
```

an end that stays put is kept, and a narrowing inside the loop bounds the result:

```py
i = 0
while (i := i + 1) < 1_000_000:
    reveal_type(i)  # LiteralRange[1, 1000000]

x = 0
while keep_going():
    x += 1
    if x > 100:
        x = 0
reveal_type(x)      # LiteralRange[0, 101]
```

this reaches functions too. `fibonacci` below returns 0, 1, or a sum of its own
results, so its inferred return type is `LiteralRange[0, None]`:

```py
def fibonacci(n: int):
    if n == 0:
        return 0
    if n == 1:
        return 1
    return fibonacci(n - 1) + fibonacci(n - 2)
```

a loop that only toggles between a few literals keeps them, as in
`i = 1 - i`, which stays `Literal[0, 1]`

opening an end is always sound, but it can lose a bound the loop never crosses:

- a loop that cycles through more values than it takes to widen loses both
    bounds. `i = (i + 1) % 6` gives `LiteralRange[None, None]`, although every value
    lies between 0 and 5
- counting down with `i -= 2` from 10 gives `Literal[10] | LiteralRange[None, 9]`

## promotion

a range promotes to `int` wherever an int literal does. a range written in an
annotation is not promoted, as a literal written in one is not, but the result
of an operation and the values a `range(...)` yields are:

```py
from ty_extensions import LiteralRange

def f(x: LiteralRange[0, 10]):
    reveal_type([x])      # list[LiteralRange[0, 10]]
    reveal_type([x + 1])  # list[int]

reveal_type([i for i in range(10)])  # list[int]
```

a generator expression keeps the range as its element type:

```py
reveal_type(x for x in range(10))  # GeneratorType[LiteralRange[0, 10], None, None]
```

## template literal types

a range in a [template literal type](template-literal-types.md) hole stands for
the decimal spellings of the ints inside it:

```by
from ty_extensions import LiteralRange

a: f"v{LiteralRange[0, 10]}" = "v5"    # ok
b: f"v{LiteralRange[0, 10]}" = "v50"   # error
c: f"v{LiteralRange[0, 10]}" = "v-1"   # error
```

## at runtime

each range is an object of its own at runtime, a class whose `isinstance` accepts
the exact ints between its ends. in a `.by` file, `LiteralRange[0, 10]` evaluates
to that class, so `get_type_hints` reads a range annotation as the range it names,
and tells one range from another. `LiteralRange[5, 6]` evaluates to `Literal[5]`,
as it reads to the checker

a range annotation is emitted as written. a [type test](identity-swap.md)
against a range in a `.by` file checks the value's class and its ends, with an
open end left out:

| basedpython                  | python output                      |
| ---------------------------- | ---------------------------------- |
| `x is LiteralRange[0, 10]`   | `(type(x) is int and 0 <= x <= 9)` |
| `x is LiteralRange[None, 9]` | `(type(x) is int and x <= 8)`      |

`type(x) is int` refuses a `bool` or an `int` subclass between the ends, as the
type does. a [checked or safe cast](checked-cast.md) to a range runs the same
test, so `a cast! LiteralRange[0, 10]` needs no `erased-cast-argument`, and so
does a runtime [soundness check](soundness.md) of a value declared as a range

a type argument that is a range, written or solved, is
[recorded](type-reification.md) as the range, as a literal type argument is
recorded as the literal. a [parametric type test](parametric-type-tests.md) or a
cast against a specialization holding a range checks the range:

```by
from ty_extensions import LiteralRange

class Box[T]:
    def __init__(self, value: T):
        self.value = value

def small() -> LiteralRange[0, 3]:
    return 1

def is_small_box(x: object) -> bool:
    return x is Box[LiteralRange[0, 3]]

is_small_box(Box(small()))   # True: `Box(small())` is a `Box[LiteralRange[0, 3]]`
is_small_box(Box[int](99))   # False
```

a template hole holding a range has no regular expression to test it with, so
a cast to `f"id{LiteralRange[0, 10]}"` checks only that the value is a `str`,
and is reported as `erased-cast-argument`

## limitations

- an `int` with ranges removed from it is not seen to fit a union whose members
    cover what it removed between them. below, `x` is every int but -3 to -1 and 1
    to 3. the first member of the union holds every int but -2 to 2, and `0` holds
    the one value left over, so `x` fits, but the assignment is reported as an
    error:

    ```py
    from typing import Literal
    from ty_extensions import Intersection, LiteralRange, Not

    def f(x: Intersection[int, Not[LiteralRange[-3, 0]], Not[LiteralRange[1, 4]]]):
        y: Intersection[int, Not[LiteralRange[-2, 3]]] | Literal[0] = x  # error
    ```

## not supported yet

- a step in `LiteralRange`. `LiteralRange[0, 10, 2]` is an `invalid-type-form`, and a stepped
    `range(...)` iterates as the range between its ends
- ranges of anything but `int`: there are no string or float ranges
- `LiteralRange` arguments other than int literals and `None`, such as a type parameter
- folding `**`, `/`, the bitwise operators and the shifts
