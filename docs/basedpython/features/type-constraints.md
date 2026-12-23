# type parameter constraints

`T in (int, str)` declares a type parameter that is exactly one of the listed types:

```by
def f[T in (int, str)](x: T) -> T:
    return x

reveal_type(f(1))    # int
reveal_type(f("a"))  # str
```

transpiles to:

```python
def f[T: (int, str)](x: T) -> T:
    return x
```

`T` is never a subclass of one of the types, or a union of them:

```by
def g(x: int | str):
    f(x)  # error: [invalid-argument-type]
```

it can be used on functions, classes and type aliases, together with [variance](variance.md) and
[`reified`](types-at-runtime.md#reified-type-parameters-of-a-function):

```by
class Container[in out T in (int, str, bytes)]: ...

type Alias[T in (int, str)] = list[T]
```

there have to be at least two types (`invalid-type-variable-constraints`). `in` cannot be combined with a
[bound range](bound-ranges.md)

## difference from python

in python `T: (int, str)` means constraints. in basedpython it is an upper bound, the
[tuple type](tuple-types.md) `(int, str)`:

```by
# `T` is `int` or `str`
def constrained[T in (int, str)](x: T) -> T: ...

# `T` is a tuple of an `int` and a `str`
def bounded[T: (int, str)](x: T) -> T: ...
```

## older python versions

for a target before python 3.12 the output uses a `TypeVar`:

```python
from typing import TypeVar
_T = TypeVar("_T", int, str)
def f(x: _T) -> _T:
    return x
```

see also [bounds on a variadic pack](pack-bounds.md) and [generics](generics.md)
