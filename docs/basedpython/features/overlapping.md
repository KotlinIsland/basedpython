# overlapping

a parameter of type `Overlapping[T]` accepts any argument that could be a `T`:

```by
class Mapping[out Key, out Value]:
    def __contains__(self, key: Overlapping[Key]) -> bool: ...

def f(m: Mapping[int, object], o: object):
    1 in m
    o in m    # ok: an `object` can be an `int`
    "a" in m  # error: a `str` is never an `int`
```

- with `key: Key`, `o in m` would be an error
- with `key: object`, `"a" in m` would be accepted

in the body, the parameter has the upper bound of `T` as its type, which is `object` here. a
[covariant](variance.md) class can therefore use `Overlapping` with its type parameter

`Overlapping` is meant for parameters. anywhere else it is the same as the upper bound of `T`. in
a `.py` file, import it from `ty_extensions`

## in the standard library

the `__contains__` method of every container has an `Overlapping` parameter, so `in` and `not in`
are checked for each of them (`unsupported-operator`):

```by
def f(xs: list[int], b: list[bool], keys: dict[int | str, object]):
    "a" in xs     # error
    1 in b        # error: `1` is not a `bool`
    b"x" in keys  # error
```

`d[key]` and `d.get(key)` are checked in the same way

a union is accepted when any part of it overlaps. a `str | None` can be tested against a
`dict[str, int]`

`object()` is inferred as [`final object`](type-modifiers.md#a-constructor-call-is-inferred-final),
which is never an `int`. so `object() in xs` is an error, and a variable declared as `object` is
accepted

## protocols and overrides

`Overlapping` is only checked in a call. in other places the parameter has the type that the body
sees, so a `list[int]` matches this protocol:

```by
from typing import Protocol

class HasStrContains(Protocol):
    def __contains__(self, x: str, /) -> bool

xs: HasStrContains = [1, 2]
```

an override can declare the parameter as `Key`. this is unsafe, because the method can still
receive a value that is not a `Key` when it is called through the base class

## see also

- [safe variance](safe-variance.md): `SafeVariance`, which only accepts an argument that is a
    `T`
