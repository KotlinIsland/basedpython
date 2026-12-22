# required init

a subclass's constructor normally takes whatever that subclass needs: the override check leaves
`__init__` and `__new__` alone. so a call that builds through a class it can't name statically —
`t(...)` for a `t: type[A]`, `type(a)(...)`, `cls(...)`, and `dataclasses.replace(a, ...)`, which
builds a `type(a)` — may be building a subclass that takes something else

`@required_init` promises it can't: every subclass of the class it marks can be built with the
class's arguments. a subclass that breaks the promise is `incompatible-constructor-override`

```toml
[environment]
python-version = "3.13"
```

## a dataclass field narrowed below a required class

a dataclass synthesizes its constructor from its fields, so narrowing a field narrows the
constructor, and `replace` through an `A` could build a `B` holding an `int`

```py
from dataclasses import dataclass
from _basedpython_extensions import required_init

@required_init
@dataclass(frozen=True)
class A:
    a: int

@dataclass(frozen=True)
class B(A):  # snapshot: incompatible-constructor-override
    a: bool
```

```snapshot
error[incompatible-constructor-override]: `B` can't be built with the arguments `A` requires every subclass to take
  --> src/mdtest_snippet.py:10:7
   |
10 | class B(A):  # snapshot: incompatible-constructor-override
   |       ^
11 |     a: bool
   |     - `a` takes `bool` where `int` is promised
   |
  ::: src/mdtest_snippet.py:6:7
   |
 6 | class A:
   |       - `A` promises its subclasses take its arguments
info: `A` is built as `(a: int) -> A`
info: `B` is built as `(a: bool) -> B`
```

## the same override is fine without the promise

```py
from dataclasses import dataclass

@dataclass(frozen=True)
class A:
    a: int

@dataclass(frozen=True)
class B(A):  # ok
    a: bool
```

## a subclass may take a new optional argument

a new field with a default still accepts every call the promised constructor does

```py
from dataclasses import dataclass
from _basedpython_extensions import required_init

@required_init
@dataclass(frozen=True)
class A:
    a: int

@dataclass(frozen=True)
class B(A):  # ok
    b: str = ""
```

## a subclass may not require a new argument

```py
from dataclasses import dataclass
from _basedpython_extensions import required_init

@required_init
@dataclass(frozen=True)
class A:
    a: int

@dataclass(frozen=True)
class B(A):  # error: [incompatible-constructor-override]
    b: str
```

## a hand-written constructor

the promise is about the constructor, however it is written. one that takes a wider type for a
parameter accepts every call the promised constructor does

```py
from _basedpython_extensions import required_init

@required_init
class A:
    def __init__(self, a: int) -> None: ...

class Wider(A):  # ok
    def __init__(self, a: object) -> None: ...

class Narrower(A):  # error: [incompatible-constructor-override]
    def __init__(self, a: bool) -> None: ...

class Renamed(A):  # error: [incompatible-constructor-override]
    def __init__(self, b: int) -> None: ...
```

## `__new__` is part of the constructor

```py
from typing import Self
from _basedpython_extensions import required_init

@required_init
class A:
    def __new__(cls, a: int) -> Self:
        return super().__new__(cls)

class B(A):  # error: [incompatible-constructor-override]
    def __new__(cls, a: str) -> Self:
        return super().__new__(cls, 0)
```

## a metaclass `__call__` that hands on to the class

a metaclass `__call__` that returns the instance takes the call first, and `__new__` and `__init__`
take it after, so a subclass is held to the promise through both

```py
from typing import Any
from _basedpython_extensions import required_init

class Meta(type):
    def __call__[T](cls: type[T], *args: Any, **kwargs: Any) -> T:
        return super().__call__(*args, **kwargs)  # type: ignore

@required_init
class A(metaclass=Meta):
    def __init__(self, a: int) -> None: ...

class B(A):  # snapshot: incompatible-constructor-override
    def __init__(self, a: str) -> None: ...
```

```snapshot
error[incompatible-constructor-override]: `B` can't be built with the arguments `A` requires every subclass to take
  --> src/mdtest_snippet.py:12:7
   |
 9 | class A(metaclass=Meta):
   |       ----------------- `A` promises its subclasses take its arguments
10 |     def __init__(self, a: int) -> None: ...
11 |
12 | class B(A):  # snapshot: incompatible-constructor-override
   |       ^
13 |     def __init__(self, a: str) -> None: ...
   |         ------------------------------ `B`'s `__init__` is defined here
info: `A` is built behind its metaclass `__call__` as `(a: int) -> A`
info: `B` is built behind its metaclass `__call__` as `(a: str) -> B`
```

## the promise binds every descendant

a class below a subclass is held to the promise too, or it could narrow what the subclass kept

```py
from _basedpython_extensions import required_init

@required_init
class A:
    def __init__(self, a: int) -> None: ...

class B(A): ...

class C(B):  # error: [incompatible-constructor-override]
    def __init__(self, a: bool) -> None: ...
```

## the marker on the constructor marks the class

```py
from _basedpython_extensions import required_init

class A:
    @required_init
    def __init__(self, a: int) -> None: ...

class B(A):  # error: [incompatible-constructor-override]
    def __init__(self, a: bool) -> None: ...
```

## a generic class is held to the specialization it is subclassed at

```py
from _basedpython_extensions import required_init

@required_init
class Box[T]:
    def __init__(self, item: T) -> None: ...

class Same[T](Box[T]):  # ok
    def __init__(self, item: T) -> None: ...

class Ints(Box[int]):  # ok
    def __init__(self, item: int) -> None: ...

class Bools(Box[int]):  # error: [incompatible-constructor-override]
    def __init__(self, item: bool) -> None: ...
```

## a subclass's own type parameters are held fixed

a subclass is built through `type[...]` of whatever it is specialized as, so its constructor keeps
the promise at every specialization, not only at one a call could pick

```py
from _basedpython_extensions import required_init

@required_init
class Box[T]:
    def __init__(self, item: T) -> None: ...

class Mine[U](Box[int]):  # error: [incompatible-constructor-override]
    def __init__(self, item: U) -> None: ...

class Own[U](Box[int]):  # ok
    def __init__(self, item: int, extra: U | None = None) -> None: ...
```

## the promise makes a type parameter its constructor takes invariant

a frozen dataclass's field is read-only, so its type parameter is otherwise covariant. under the
promise the class is also built through `type[...]` of its own type, which passes the field in, so a
`Box[bool]` is no longer a `Box[int]`: `replace` through a `Box[int]` could pass it an `int`

```py
from dataclasses import dataclass
from _basedpython_extensions import required_init
from ty_extensions import static_assert
from ty_extensions._internal import is_assignable_to

@dataclass(frozen=True)
class Plain[T]:
    item: T

@required_init
@dataclass(frozen=True)
class Box[T]:
    item: T

@dataclass(frozen=True)
class Below[T](Box[T]): ...

static_assert(is_assignable_to(Plain[bool], Plain[int]))
static_assert(not is_assignable_to(Box[bool], Box[int]))
static_assert(not is_assignable_to(Below[bool], Below[int]))
```

## a `ParamSpec` or `TypeVarTuple` passed on to the subclass

```py
from typing import Callable
from _basedpython_extensions import required_init

@required_init
class Wraps[**P]:
    def __init__(self, f: Callable[P, int]) -> None: ...

class WrapsToo[**P](Wraps[P]): ...  # ok

@required_init
class Holds[*Ts]:
    def __init__(self, *args: *Ts) -> None: ...

class HoldsToo[*Ts](Holds[*Ts]): ...  # ok
```

## a dynamic base hides the constructor

a dynamic class ahead of the promise in the MRO may supply any constructor, so what the class is
built with is unknown and there is nothing to hold it to

```py
from typing import Any
from _basedpython_extensions import required_init

@required_init
class A:
    def __init__(self, a: int) -> None: ...

def make(base: Any):
    class B(base, A): ...  # ok
```

a constructor found ahead of the dynamic class is still known, and is held to the promise

```py
def make_own(base: Any):
    class C(base, A):  # error: [incompatible-constructor-override]
        def __init__(self, a: str) -> None: ...
```

## a promise made behind a dynamic base

a class whose constructor a dynamic base may supply can't say what its subclasses are built with, so
its marker makes no promise they are held to

```py
from typing import Any
from _basedpython_extensions import required_init

def make(base: Any):
    @required_init
    class A(base): ...  # error: [invalid-required-init]

    class B(A):  # ok
        def __init__(self, a: str) -> None: ...
```

## a field dropped from the constructor

a field a subclass takes out of `__init__` is one the promised constructor takes, and `replace`
would pass it

```py
from dataclasses import dataclass, field
from _basedpython_extensions import required_init

@required_init
@dataclass(frozen=True)
class A:
    a: int

@dataclass(frozen=True)
class B(A):  # error: [incompatible-constructor-override]
    a: int = field(init=False, default=0)
```

## the marker anywhere but a class or its constructor

```py
from _basedpython_extensions import required_init

class A:
    @required_init  # error: [invalid-required-init]
    def build(self) -> None: ...

@required_init  # error: [invalid-required-init]
def __init__() -> None: ...
```

## the marker on a constructor another decorator replaces

the promise is read off the function the class ends up holding, so a decorator that turns the marked
constructor into anything other than a function leaves the class without it, whichever side of the
marker it is applied on

```py
from typing import Any, Callable
from _basedpython_extensions import required_init

def replace_it(f: Callable[[Any, int], None]) -> Callable[[Any, int], None]:
    return f

class A:
    @replace_it
    @required_init  # error: [invalid-required-init]
    def __init__(self, a: int) -> None: ...

class B:
    @required_init  # error: [invalid-required-init]
    @replace_it
    def __init__(self, a: int) -> None: ...
```

a decorator that hands back the function it is given keeps the marker, and the promise is made

```py
from typing import Callable
from typing_extensions import deprecated

def keep_it[F: Callable[..., Any]](f: F) -> F:
    return f

class C:
    @keep_it
    @required_init
    def __init__(self, a: int) -> None: ...

class C2(C):  # error: [incompatible-constructor-override]
    def __init__(self, a: bool) -> None: ...

class D:
    @deprecated("use `make`")
    @required_init
    def __init__(self, a: int) -> None: ...

class D2(D):  # error: [incompatible-constructor-override]
    def __init__(self, a: bool) -> None: ...
```

## a marked function bound as a constructor

a function defined outside the class is not a constructor where it is defined, so its marker is
reported there and makes no promise

```py
from _basedpython_extensions import required_init

@required_init  # error: [invalid-required-init]
def init(self, a: int) -> None: ...

class A:
    __init__ = init

class B(A):  # ok
    def __init__(self, a: bool) -> None: ...
```

## a protocol, a `TypedDict` or an enum can't make the promise

none of them is built through `type[...]` of the class its subclasses inherit from: a protocol's
implementations needn't subclass it, a `TypedDict` is never a class at runtime, and a call looks an
enum's member up. the marker makes no promise, so their subclasses aren't held to one

```py
from enum import Enum
from typing import Protocol, TypedDict
from _basedpython_extensions import required_init

@required_init
class P(Protocol):  # error: [invalid-required-init]
    def __init__(self, a: int) -> None: ...

class Impl(P):  # ok
    def __init__(self, a: str) -> None: ...

@required_init
class TD(TypedDict):  # error: [invalid-required-init]
    a: int

class TD2(TD):  # ok
    b: str

@required_init
class E(Enum):  # error: [invalid-required-init]
    def __init__(self, a: int) -> None: ...
```

## a constructor that takes `Self`

`Self` is each subclass's own type, so a subclass of `Node` that inherits its constructor takes only
its own instances where the promise takes any `Node`. no class below it could keep the promise, so
the promise is reported, and holds none of them to it

```py
from typing import Self
from _basedpython_extensions import required_init

@required_init
class Node:  # snapshot: invalid-required-init
    def __init__(self, parent: Self | None = None) -> None: ...

class Leaf(Node): ...  # ok
```

```snapshot
error[invalid-required-init]: `Node` can't promise what its subclasses are built with, because a subclass that inherits its constructor can't take its arguments
 --> src/mdtest_snippet.py:5:7
  |
5 | class Node:  # snapshot: invalid-required-init
  |       ^^^^
info: `parent` takes `Self`, which is each subclass's own type, so a subclass takes only its own instances where the promise takes any instance of `Node`
info: `Node` is built as `(parent: Node | None = None) -> Node`
help: a parameter whose type doesn't narrow with `Self` takes the same arguments in every subclass
```

a `Self` inside a container narrows too, and so does one in a constructor the class inherits

```py
class Base:
    def __init__(self, children: list[Self]) -> None: ...

@required_init
class Tree(Base): ...  # error: [invalid-required-init]
```

## a dataclass field typed `Self`

```py
from dataclasses import dataclass
from typing import Self
from _basedpython_extensions import required_init

@required_init
@dataclass(frozen=True)
class Node:  # error: [invalid-required-init]
    parent: Self | None = None

@dataclass(frozen=True)
class Leaf(Node): ...  # ok
```

## a `Self` that only widens keeps the promise

a parameter that takes a callable of `Self` accepts more as `Self` narrows: a callback that takes
any `Node` also takes a `Leaf`. so a subclass that inherits the constructor keeps the promise, and
one that narrows the parameter breaks it

```py
from typing import Callable, Self
from _basedpython_extensions import required_init

@required_init
class Node:
    def __init__(self, visit: Callable[[Self], None]) -> None: ...

class Leaf(Node): ...  # ok

class Narrow(Node):  # error: [incompatible-constructor-override]
    def __init__(self, visit: int) -> None: ...
```

a `__new__` that returns `Self`, or takes `cls: type[Self]`, takes nothing that narrows

```py
@required_init
class Built:
    def __new__(cls: type[Self], a: int) -> Self:
        return super().__new__(cls)

class Narrower(Built):  # error: [incompatible-constructor-override]
    def __new__(cls, a: bool) -> Self:
        return super().__new__(cls, 0)
```

## a synthesized constructor shadows a base's `Self`

what a dataclass is built with is the constructor its fields synthesize, whatever `__init__` a base
defines, so its promise is read off that constructor

```py
from dataclasses import dataclass
from typing import Self
from _basedpython_extensions import required_init

class Base:
    def __init__(self, other: Self | None = None) -> None: ...

@required_init
@dataclass(frozen=True)
class D(Base):  # ok
    a: int | str

@dataclass(frozen=True)
class E(D):  # error: [incompatible-constructor-override]
    a: int
```

## `required init` in a basedpython file

the `required` keyword on an `init(...)` makes the promise, as the marker on the class does

```by
class A:
    required init(a: int)

class Wider(A):  # ok
    init(a: object)

class Narrower(A):  # error: [incompatible-constructor-override]
    init(a: bool)
```

## `@required_init` needs no import in a basedpython file

a data class has no `init(...)` to put the keyword on, so it takes the marker, which a basedpython
file has in scope

```by
@required_init
frozen data class A:
    a: int

frozen data class B(A):  # error: [incompatible-constructor-override]
    a: bool
```

## `required` on anything but a constructor

```by
class A:
    required def build(self): ...  # error: [invalid-syntax]
```

## `required` on a constructor another decorator replaces

```by
from typing import Any, Callable

def replace_it(f: Callable[[Any, int], None]) -> Callable[[Any, int], None]:
    return f

class A:
    @replace_it
    required def __init__(self, a: int): ...  # error: [invalid-required-init]
```

## `required` on a binding

```by
class A:
    required a: int = 1  # error: [invalid-syntax]
```

## `required` in an extension

an extension adds members to a class it doesn't define, and none of them is its constructor

```by
extension int:
    # error: [invalid-syntax] "`required` can't be used in an extension, which doesn't define its class's constructor"
    required def __init__(self, a: int): ...
```

## `@required_init` in an extension

```by
extension int:
    # error: [invalid-required-init] "`@required_init` cannot be applied to `__init__` in an extension, which doesn't define its class's constructor"
    @required_init
    def __init__(self, a: int): ...
```

## a python module imports the marker from `basedpython_extensions`

```toml
[environment]
python-version = "3.13"
python = "/.venv"
```

`/.venv/<path-to-site-packages>/basedpython_extensions/__init__.py`:

```py
def required_init[T](declaration: T, /) -> T:
    return declaration
```

`main.py`:

```py
from basedpython_extensions import required_init

@required_init
class A:
    def __init__(self, a: int) -> None: ...

class B(A):  # error: [incompatible-constructor-override]
    def __init__(self, a: bool) -> None: ...
```
