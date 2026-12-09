# Float literals

## Basic

```py
reveal_type(1.0)  # revealed: float
```

## basedpython: infinity and not-a-number

`float.inf` / `float.nan` (and `-float.inf`) are the special float-literal types. python has no
literal syntax for them, so they only exist in basedpython source — the transpiler erases them to
plain `float`.

### the literal types

bound as parameters so the inferred type can be revealed:

```by
def f(pos: float.inf, neg: -float.inf, nan: float.nan) -> None:
    reveal_type(pos)  # revealed: inf
    reveal_type(neg)  # revealed: -inf
    reveal_type(nan)  # revealed: nan
```

### each is a subtype of `float`

a special float literal is assignable to `float`, but a plain `float` is not assignable back to the
literal:

```by
def f(inf: float.inf, x: float) -> None:
    a: float = inf
    # error: [invalid-assignment]
    b: float.inf = x
```

### infinities keep their sign

`float.inf` and `-float.inf` are distinct types:

```by
def f(pos: float.inf) -> None:
    # error: [invalid-assignment]
    neg: -float.inf = pos
```

### nan is signless

every nan literal is the same type, so `-float.nan` is just `float.nan`:

```by
def f(nan: float.nan) -> None:
    also_nan: -float.nan = nan
    reveal_type(also_nan)  # revealed: nan
```

### in a return annotation

```by
def f() -> float.inf:
    return float("inf")

reveal_type(f())  # revealed: inf
```

### inferred from a `float(...)` call

`float("inf")` is python's spelling of the value, so it infers the literal type the `float.inf`
annotation spells:

```by
a = float("inf")
reveal_type(a)  # revealed: inf

b: float.inf = float("inf")
c: -float.inf = float("-inf")
d: float.nan = float("nan")
```

### other literal arguments

any literal argument the constructor can convert folds to the float it constructs:

```by
reveal_type(float())  # revealed: 0.0
reveal_type(float("1.5"))  # revealed: 1.5
reveal_type(float("+Infinity"))  # revealed: inf
reveal_type(float(2))  # revealed: 2.0
reveal_type(float(True))  # revealed: 1.0
reveal_type(float(1.5))  # revealed: 1.5
```

### non-literal arguments

a call the checker cannot evaluate constructs an ordinary `float` — spelled
[`final float`](../basedpython_type_modifiers.md), as every constructor call is:

```by
def f(x: str, y: list[str]) -> None:
    reveal_type(float(x))  # revealed: final float
    # python accepts underscores and surrounding whitespace, which we don't parse
    reveal_type(float("1_000.5"))  # revealed: final float
    # error: [refutable-unpacking]
    reveal_type(float(*y))  # revealed: final float
```

### python files infer `float`

a python file infers a plain `float`, unless it asks for
[float literal types](#basedpython-float-literal-types-in-python-files):

```py
reveal_type(float("inf"))  # revealed: float
```

## basedpython: float literal types in python files

`analysis.float-literal-types` gives a python file the float literal types a `.by` file always
infers

```toml
[analysis]
float-literal-types = true
```

### the literal types

they are displayed bare, as a `.by` file writes them, since python has no `Literal` spelling for one

```py
reveal_type(1.5)  # revealed: 1.5
reveal_type(-1.5)  # revealed: -1.5
reveal_type(1 / 2)  # revealed: 0.5
reveal_type(float("inf"))  # revealed: inf
```

### arithmetic folds as python computes it

```py
reveal_type(0.1 + 0.2)  # revealed: 0.30000000000000004
reveal_type(1.0 // 0.1)  # revealed: 9.0
reveal_type(2**-1)  # revealed: 0.5
```

an operation that raises does not fold

```py
# error: [division-by-zero]
reveal_type(1.0 / 0)  # revealed: int | float
reveal_type(10.0**400)  # revealed: int | float
```

### a variable keeps the literal type

```py
x = 1.5
reveal_type(x)  # revealed: 1.5

def f(y: float) -> None:
    reveal_type(y + x)  # revealed: float
```

### a widened literal is what `float` widens to

where an inferred type is widened, a float literal becomes what a `float` would, `int | float` under
the typing spec's special case

```py
reveal_type([1.5])  # revealed: list[int | float]

class C:
    rate = 0.5

    def __init__(self) -> None:
        self.v = 1.5

reveal_type(C().v)  # revealed: int | float
reveal_type(C().rate)  # revealed: int | float
```

so a value the literal stood for can be replaced by an `int`

```py
def scale(factor=0.5):
    return factor

scale(1)  # ok

from typing import TypeVar

T = TypeVar("T")

def wrap(x: T) -> list[T]:
    return [x]

wrap(1.5).append(1)  # ok
C().rate = 1  # ok

scale_by = lambda v=0.5: v
scale_by(1)  # ok
```

a literal folded from an operation or a `float(...)` call widens the same way

```py
class D:
    half = 1 / 2
    negative = -0.5
    parsed = float("0.5")

reveal_type(D().half)  # revealed: int | float
reveal_type(D().negative)  # revealed: int | float
reveal_type(D().parsed)  # revealed: int | float
```

### a constant widens as the module widening it does

where the literal was written does not matter: a python module widens a `.by` constant as far as it
widens `float`

`strict.by`:

```by
HALF = 0.5
```

```py
from typing import TypeVar
from strict import HALF

class K:
    v = HALF

reveal_type(K().v)  # revealed: int | float
K().v = 1  # ok

def scale(factor=HALF):
    return factor

scale(1)  # ok
reveal_type([HALF])  # revealed: list[int | float]

T = TypeVar("T")

def wrap(x: T) -> list[T]:
    return [x]

reveal_type(wrap(HALF))  # revealed: list[int | float]
```

and a `.by` module holds a python constant to `float`, as it holds its own

`loose.py`:

```py
HALF = 0.5
```

`reader.by`:

```by
from loose import HALF

class K:
    v = HALF

reveal_type(K().v)  # revealed: float

def scale(factor=HALF):
    return factor

scale(1)  # error: [invalid-argument-type]
reveal_type([HALF])  # revealed: list[float]

def wrap[T](x: T) -> list[T]:
    return [x]

reveal_type(wrap(HALF))  # revealed: list[float]
```

### an annotation still cannot spell one

python's typing has no literal type for a float, so a python annotation cannot write the type that
is inferred

```py
from typing import Literal

a: Literal[1.5]  # error: [invalid-type-form]
b: 1.5  # error: [invalid-type-form]
```

### complex literals stay `.by`-only

```py
reveal_type(2j)  # revealed: complex
```

## basedpython: float literal types with `strict-float`

`strict-float` holds a widened float literal to `float`, as it does a `float`

```toml
[analysis]
float-literal-types = true
strict-float = true
```

```py
reveal_type([1.5])  # revealed: list[float]

class C:
    rate = 0.5

    def __init__(self) -> None:
        self.v = 1.5

reveal_type(C().v)  # revealed: float
reveal_type(C().rate)  # revealed: float

def scale(factor=0.5):
    return factor

# error: [invalid-argument-type]
scale(1)

from typing import TypeVar

T = TypeVar("T")

def wrap(x: T) -> list[T]:
    return [x]

# error: [invalid-argument-type]
wrap(1.5).append(1)
```
