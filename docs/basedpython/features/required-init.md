# required init

`required init` promises that every subclass of a class can be built with the
class's arguments. a subclass that takes less is an error:

```by
class Point:
    required init(let x: int)

class Labelled(Point):
    init(let x: int, let label: str = "")  # ok: it takes more

class Flag(Point):  # error: [incompatible-constructor-override]
    init(let x: bool)
```

`required` is a modifier on a constructor, written ahead of `init(...)` like
`final` or `private`. it has nothing behind it at runtime, so it lowers to a
plain constructor:

```python
class Point:
    def __init__(self, x: int):
        self.x: int = x
```

## why

a subclass's constructor is otherwise free to take whatever that subclass needs,
so a call that builds through a class it can't name may be building a subclass
that takes something else:

```by
def copy_of(p: Point) -> Point:
    return type(p)(p.x)   # a `Flag` would be built with an `int`
```

the same goes for `t(...)` with a `t: type[Point]`, `cls(...)` in a classmethod,
and `dataclasses.replace(p, ...)`, which builds a `type(p)`. with `required init`
on `Point`, arguments that `Point`'s constructor accepts build any subclass of
it too, so a call checked against `Point` is safe whatever class it builds.
`copy.replace` and `__replace__` are checked against the fields;
`dataclasses.replace` takes its changes as `**changes: Any`, so what it is passed
isn't checked at all

## what a subclass may do

a subclass may take more than the promised constructor:

- a wider type for a parameter (`init(x: object)`)
- a new parameter with a default

and it may not take less:

- a narrower type for a parameter (`init(x: bool)`)
- a new parameter without a default
- a parameter dropped or renamed

the constructor is the whole of what building the class calls: `__new__`,
`__init__` and a metaclass's `__call__` together. the promise binds every class
below the one that makes it, however far down

a class with a base whose type is only known at runtime (an `Any`) is held to
the promise only where its constructor is found ahead of that base, since the
base may supply any constructor at all

## generic classes

a subclass is held to the promise at the specialization it inherits:

```by
class Box[T]:
    required init(item: T)

class Ints(Box[int]):
    init(item: int)  # ok

class Flags(Box[int]):  # error: [incompatible-constructor-override]
    init(item: bool)
```

a subclass's own type parameters are not solved to fit: `class Mine[U](Box[int])`
taking an `item: U` is an error, because a `Mine[str]` would be built with an
`int`

the promise also makes a type parameter its constructor takes invariant. a
frozen data class's field is read-only, so its type parameter would otherwise be
covariant, but a class bound by the promise is built through `type[...]` of its
own type, which passes the field back in. so a `Box[bool]` is not a `Box[int]`,
or `replace` through the `Box[int]` could put an `int` in it

## data classes

a data class has no `init(...)` to put the keyword on: its constructor comes from
its fields. `@required_init` on the class makes the same promise, and a basedpython
file has it in scope without an import:

```by
@required_init
frozen data class Point:
    x: int

frozen data class Flag(Point):  # error: [incompatible-constructor-override]
    x: bool
```

a frozen field may otherwise be narrowed in a subclass, since nothing writes it
after construction. but `replace` writes it through the constructor:
`replace(cast(Point, Flag(True)), x=2)` builds a `Flag` holding `2`. that is the
call the promise makes safe, at the price of the narrowed field

like the other checker markers, the decorator is erased from the emitted python

## in python

a python module imports the marker from `basedpython.markers`, and a stub from
`ty_extensions`. on a class it marks the class; on the class's own `__init__` or
`__new__` it marks the class too:

```python
from dataclasses import dataclass
from basedpython.markers import required_init

@required_init
@dataclass(frozen=True)
class Point:
    x: int
```

anywhere else it is `invalid-required-init`, and `required` anywhere but a
constructor is a syntax error. the same holds for each of these, which are
`invalid-required-init` too:

- a protocol, a `TypedDict` or an enum. their subclasses aren't built through
    `type[...]` of the class they inherit from, so the marker makes no promise
    and binds nothing below them
- an `__init__` or `__new__` in an [extension](extensions.md), which isn't its
    class's constructor
- the marker on a constructor that another decorator, on either side of it,
    turns into something other than a function: the class is left without the
    marked function. mark the class instead
- the marker on a class whose constructor a base only known at runtime (an
    `Any`) may supply, which can't say what its subclasses are built with
- the marker on a class whose constructor takes a parameter that narrows with
    `Self` (`parent: Self`, `children: list[Self]`). `Self` is each subclass's
    own type, so no subclass takes what the promise does. a `Self` that only
    widens, such as `visit: Callable[[Self], None]`, keeps the promise

```by
@required_init
class Node:  # error: [invalid-required-init]
    init(parent: Self? = None)
```

reverse transpiling a python module turns the marker on a class's own `__init__`
or `__new__` into the `required` keyword, and leaves it a decorator on a class.
a decorator that only shares the marker's name is left alone
