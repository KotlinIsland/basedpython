# the class object of a generic class

```toml
[environment]
python-version = "3.13"
```

a generic class is one object at runtime, whatever it is specialized to. `type(x)` is the same `Box`
for a `Box[int]` and a `Box[str]`, so `type[Box[int]]` and `type[Box[str]]` overlap even where `Box`
is invariant and no instance is both

## two specializations share their class

```py
from ty_extensions import Intersection

class Box[T]:
    value: T

def same_class(x: Box[int], y: Box[str]):
    reveal_type(type(x) is type(y))  # revealed: bool

def narrowed(a: type[Box[int]], b: type[Box[str]]):
    if a is b:
        reveal_type(a)  # revealed: type[Box[int]] & type[Box[str]]

def instances(x: Intersection[Box[int], Box[str]]):
    reveal_type(x)  # revealed: Never
```

## a subclass that fixes the type argument

`IntBox` is only ever a `Box[int]`, so no class derives from it and is a `Box[str]` too. `Pair`
passes its own parameter on, so it can be either

```py
from ty_extensions import static_assert
from ty_extensions._internal import is_disjoint_from

class Box[T]:
    value: T

class IntBox(Box[int]): ...

class Pair[T](Box[T]):
    other: T

class ListBox[T](Box[list[T]]): ...

static_assert(is_disjoint_from(type[IntBox], type[Box[str]]))
static_assert(not is_disjoint_from(type[IntBox], type[Box[int]]))
static_assert(not is_disjoint_from(type[Pair[int]], type[Box[str]]))
static_assert(is_disjoint_from(type[ListBox[int]], type[Box[str]]))
static_assert(not is_disjoint_from(type[ListBox[int]], type[Box[list[str]]]))
```
