# typeshed improvements

basedpython comes with its own version of [typeshed](https://github.com/python/typeshed), the types of the standard
library. it is written in basedpython, and some of the types are different

## type fixes

### mapping keys are covariant

a `Mapping[str, int]` is a `Mapping[object, int]`. in typeshed the key is invariant:

```by
def f(m: Mapping[object, int]): ...

f(dict[str, int](a=1))  # ok
```

the key of `MutableMapping` is still invariant

### a group of a `re` match is optional

a group that did not take part in the match is `None`. typeshed uses `Any` for this case, so the mistake is not
reported there:

```by
import re

def f(pattern: str, text: str):
    m = re.match(pattern, text)
    if m:
        m.group(1).upper()  # error: `upper` is not defined on `None`
```

this applies to `Match.group`, `Match.groups`, `Match.groupdict`, `Match.__getitem__` and the `split` functions. when
the pattern is a literal, the [groups in the pattern](regex-groups.md) are used instead

### membership tests check for overlap

`x in xs` is an error when `x` can never be an element of `xs`. the parameter is
[`Overlapping[Element]`](overlapping.md), where typeshed has `object`:

```by
def f(xs: list[int], o: object):
    1 in xs    # ok
    o in xs    # ok, `object` overlaps `int`
    "a" in xs  # error
```

the key of `Mapping.get`, `Mapping.__getitem__` and the same methods of `dict` is checked in the same way

### a new container can be widened

a `list[int]` cannot be assigned to a `list[int | None]`. the result of a method that makes a new container, such as
`list.copy`, `list.__add__`, `dict.copy` or a set operation, can be:

```by
a: list[int] = [1]
b: list[int | None] = a.copy()  # ok

reveal_type(a.copy())  # list[int]
```

### `functools.cache` keeps the signature

the arguments of a cached function are checked. in typeshed any arguments are accepted:

```by
from functools import cache

@cache
def f(x: int) -> int:
    return x

f(1, 2, 3)  # error
```

this works for methods, and for `lru_cache` too

a cache hashes the arguments of each call, so they have to be hashable. for a cached method, so
does the instance it is called on. `lru_cache(maxsize=0)` stores nothing, so it takes any
arguments:

```by
from functools import cache, lru_cache

@cache
def f(xs: list[int]) -> int:
    return len(xs)

f([1])  # error

@lru_cache(maxsize=0)
def g(xs: list[int]) -> int:
    return len(xs)

g([1])  # ok
```

### hashable keys are required

the key of `dict` and `frozendict`, and the element of `set` and `frozenset`, have to be `Hashable`:

```by
def f(a: dict[list[int], int]): ...  # error
```

### covariance in `builtins`

`frozendict` is covariant in its key and value, and the value of `type.__dict__` is covariant

### `local` parameters

builtins that don't keep a reference to their argument, such as `len` and `isinstance`, take it as
[`local`](local-lifetimes.md)

### context managers have to define `__enter__`

`AbstractContextManager.__enter__` and `AbstractAsyncContextManager.__aenter__` are abstract, so a subclass that does
not define the method cannot be instantiated

### `NotImplementedType` is not `Any`

in typeshed `types.NotImplementedType` is a subclass of `Any`, so `return NotImplemented` is accepted by every return
type. here it is a normal class. an operator method that returns `NotImplemented` has to include `NotImplementedType` in
its return type, see [operator dispatch](operator-dispatch.md#rejecting-by-value)

### removed

- overloads that are only there for mypy or pyright, such as some of those of `getattr`
- `builtins.function` and `typing.AwaitableGenerator`, which do not exist at runtime

## how the types are written

these do not change what a type means. they are what you see in the editor when you go to the definition of something in
the standard library:

- type parameters are written in the header of the class or function, with their [variance](variance.md) and a readable
    name, such as `Key` for `_KT_co`
- protocols use [`protocol C`](inline-protocol.md)
- callables are written as [`(A, B) -> R`](callable.md), literals as [`a | b`](literal-types.md), and tuples as
    [`(*: X)`](tuple-types.md)
- [`final`](modifiers.md) is a modifier for classes, functions and variables
- `__init__` is written as [`init(self, ...)`](init-method.md)
- a `-> None` that is not needed is [left out](sound-types.md)
- a read-only property that is not computed is written as [`let name: T`](properties.md)
- type aliases use `type X = V`, with `private` when they are only used in their own module
- `Any` is written as [`dynamic`](dynamic.md)
- names that basedpython [provides without an import](implicit-typing.md) are not imported
