# precise unsolved type variables

a type variable that no argument of a call determines is solved to `Never`:

```python
def f[T]() -> T:
    raise NotImplementedError

a = f()  # Never
```

python type checkers use `Unknown` here, which accepts any use of `a`. the typing specification calls
this the [gradual guarantee]

- it applies to `.py` files as well as `.by` files
- the default of a type parameter, as in `def f[T = str]()`, is used instead when there is one
- `ParamSpec`, `TypeVarTuple` and [keyword-variadic packs](keyword-variadic.md) are not affected
- when there are too many combinations of argument types to infer, the type variable is `Unknown`
- an unsolved [reified](types-at-runtime.md#reified-type-parameters-of-a-function) type parameter is always an error
    (`unspecialized-reified-generic`)

## functions

for a function, `Never` is only used where the type variable is covariant, such as a return type of
`T` or `Sequence[T]`. where it is invariant or contravariant, the result is `Unknown`, because
`Never` would make it unusable:

```python
def build[T](key: T | None) -> dict[T, int]:
    return {}

reveal_type(build(None))  # dict[Unknown, int]
```

nothing could be added to a `dict[Never, int]`. in the same way, a function that takes a `Never`
could not be called:

```python
from collections.abc import Callable

def sink(x): ...

def pipe[A, B](f: Callable[[A], B]) -> Callable[[A], B]:
    return f

reveal_type(pipe(sink))  # (Unknown, /) -> None
```

## classes

when a class is constructed, its unsolved type parameters are `Never` whatever their variance:

```by
class Cell[in out T]:
    def __init__(self, *values: T): ...
    def add(self, value: T): ...

reveal_type(Cell())  # final Cell[Never]
```

`[]` is a `list[Never]` for the same reason. the type is widened when the value is first used, see
[fluid specializations](fluid-specializations.md)

a type parameter stays `Unknown` when an argument was passed for it but did not determine it, or was
passed to a parameter of type `Any`:

```python
import operator
from collections import defaultdict
from typing import Any

def f(ints: list[int], other: Any):
    reveal_type(map(operator.add, ints, other))  # map[Unknown]

reveal_type(defaultdict(list))  # defaultdict[Never, Unknown]
```

## reachability

the code after a call that returns `Never` is normally unreachable. it stays reachable when the
`Never` comes from an unsolved type variable:

```python
def f[T]() -> T:
    raise NotImplementedError

def g():
    x = 1
    f()
    reveal_type(x)  # Literal[1], still reachable
```

a type variable that is solved to `Never` by an argument, as in `identity(exit())`, does end the
flow

## configuration

this is on by default, and off under the `ty-compatible` [preset](../configuration.md#the-preset).
to turn it off:

```toml
[tool.basedpython.analysis]
precise-unsolved-typevars = false
```

in an override, the option applies to the functions that the matching files declare, wherever they
are called:

```toml
[[tool.basedpython.overrides]]
include = ["vendor/**"]

[tool.basedpython.overrides.analysis]
precise-unsolved-typevars = false
```

## see also

- [sound types](sound-types.md)
- [fluid specializations](fluid-specializations.md)

[gradual guarantee]: https://typing.python.org/en/latest/spec/concepts.html#the-gradual-guarantee
