# required init

`required init` makes every subclass accept the arguments of the class's constructor. a subclass that
does not is an error:

```by
class Point:
    required init(let x: int)

class Labelled(Point):
    init(let x: int, let label: str = "")  # ok: it takes more

class Flag(Point):  # error: [incompatible-constructor-override]
    init(let x: bool)
```

`required` is written before `init(...)`, `def __init__` or `def __new__`. it is an error on anything
else. it has no effect at runtime, and `Point` transpiles to an ordinary class:

```python
class Point:
    def __init__(self, x: int):
        self.x: int = x
```

without `required`, a subclass can have any constructor. a call that creates an instance through a
class it does not know can then fail:

```by
class Point:
    init(let x: int)

def copy_of(p: Point) -> Point:
    return type(p)(p.x)  # a subclass can need other arguments
```

this also applies to calling a `type[Point]`, to `cls(...)` in a classmethod, and to
`dataclasses.replace(p, ...)`

## what a subclass can change

a subclass can have:

- a wider type for a parameter: `init(x: object)`
- a new parameter with a default

a subclass cannot have:

- a narrower type for a parameter: `init(x: bool)`
- a new parameter without a default
- fewer parameters, or a parameter with another name

the check includes `__init__`, `__new__`, and the `__call__` of a metaclass. it applies to indirect
subclasses too

when a subclass has another base of type `Any`, it is only checked if its constructor comes before
that base in the mro

## generic classes

a subclass is checked against the type arguments it gives to the base:

```by
class Box[T]:
    required init(item: T)

class Ints(Box[int]):
    init(item: int)  # ok

class Flags(Box[int]):  # error: [incompatible-constructor-override]
    init(item: bool)
```

`class Mine[U](Box[int])` with `init(item: U)` is an error too, because a `Mine[str]` does not accept
an `int`

a type parameter that the constructor takes is [invariant](variance.md). this includes the type
parameter of a frozen data class, which is covariant without `required`

## data classes

the constructor of a data class comes from its fields, so there is no `init` to put the keyword on.
use the `@required_init` decorator on the class. it does not need an import in a `.by` file:

```by
@required_init
frozen data class Point:
    x: int

frozen data class Flag(Point):  # error: [incompatible-constructor-override]
    x: bool
```

the narrower field is allowed without `@required_init`. `replace` can then create a `Flag` with an
`int` in it:

```by
from dataclasses import replace

frozen data class Point:
    x: int

frozen data class Flag(Point):
    x: bool

p: Point = Flag(True)
print(replace(p, x=2))  # Flag(x=2)
```

the arguments of `copy.replace` and `__replace__` are checked against the fields. the arguments of
`dataclasses.replace` are not checked

the decorator is removed from the output

## in python

in a `.py` file or a stub, import the decorator from
[`basedpython_extensions`](basedpython-extensions.md). it can be used on the class, or on its
`__init__` or `__new__`:

```python
from dataclasses import dataclass
from basedpython_extensions import required_init

@required_init
@dataclass(frozen=True)
class Point:
    x: int
```

## where it is not allowed

these are `invalid-required-init` errors:

- the decorator on a function that is not a constructor
- a protocol, a `TypedDict` or an enum
- an `__init__` or `__new__` in an [extension](extensions.md)
- a constructor with another decorator that returns something other than a function. put
    `@required_init` on the class instead
- a class that can get its constructor from a base of type `Any`
- a constructor with a parameter whose type contains `Self`, such as `parent: Self` or
    `children: list[Self]`. every subclass has another type for it. a callable that takes `Self`,
    `visit: (Self) -> None`, is allowed

```by
@required_init
class Node:  # error: [invalid-required-init]
    init(parent: Self? = None)
```
