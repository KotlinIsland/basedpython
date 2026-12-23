# Descriptor overrides

python looks for a `__get__` on the class of a value stored in a class, and where it finds one,
reading the attribute gives what `__get__` returns. a class without one is read as itself, so it is
treated as having a `__get__` that returns the value. a subclass that defines one overrides it

```toml
[environment]
python-version = "3.13"
```

## A `__get__` returns a value of the base

`C.a` is declared to be an `A`, and a `B` is one, but `C().a` would be an `int`

```py
class A:
    size: int = 1

class B(A):
    # snapshot: invalid-descriptor-override
    def __get__(self, *_) -> int:
        return 1

class C:
    a: A = B()

reveal_type(C().a)  # revealed: A
```

```snapshot
error[invalid-descriptor-override]: `B.__get__` returns `int`, which is not assignable to `A`
 --> src/mdtest_snippet.py:6:9
  |
6 |     def __get__(self, *_) -> int:
  |         ^^^^^^^
  |
 ::: src/mdtest_snippet.py:1:7
  |
1 | class A:
  |       - `A` has no `__get__`
info: reading a class attribute typed `A` gives the value it holds, but for a value of class `B` it gives what `__get__` returns
```

returning the base, or a subclass of it, keeps the declaration true

```py
class ReturnsBase(A):
    def __get__(self, instance: object, owner: type) -> A:
        return A()

class ReturnsSelf(A):
    def __get__(self, instance: object, owner: type | None = None) -> "ReturnsSelf":
        return self
```

## A `__get__` over another is an ordinary override

```py
class A: ...

class B(A):
    def __get__(self, instance: object, owner: type) -> int:  # error: [invalid-descriptor-override]
        return 1

class C(B):
    def __get__(self, instance: object, owner: type) -> bool:  # ok
        return True

class D(B):
    def __get__(self, instance: object, owner: type) -> A:  # error: [incompatible-method-override]
        return A()

class Inherits(B): ...  # ok: reported for `B`
```

## Every receiver is accepted

an attribute typed `A` may be in any class, so a `__get__` that takes only a `Model` is handed
instances it doesn't accept

```py
class Model: ...
class A: ...

class ForModel(A):
    # snapshot: invalid-descriptor-override
    def __get__(self, instance: Model | None, owner: type) -> A:
        return self
```

```snapshot
error[invalid-descriptor-override]: `ForModel.__get__` does not accept every read through an instance
 --> src/mdtest_snippet.py:6:9
  |
2 | class A: ...
  |       - `A` has no `__get__`
3 |
4 | class ForModel(A):
5 |     # snapshot: invalid-descriptor-override
6 |     def __get__(self, instance: Model | None, owner: type) -> A:
  |         ^^^^^^^
info: reading a class attribute typed `A` gives the value it holds, but for a value of class `ForModel` it gives what `__get__` returns
```

one generic over its receiver takes any

```py
class ForAny(A):
    def __get__[T](self, instance: T, owner: type[T]) -> A:  # ok
        return self
```

## Overloads

each read is answered by the overload it matches

```py
from typing import Self, overload

class Model: ...
class A: ...

class Both(A):
    @overload
    def __get__(self, instance: None, owner: type) -> Self: ...
    @overload
    def __get__(self, instance: object, owner: type) -> A: ...
    def __get__(self, instance: object, owner: type) -> A:
        return self
```

python passes `None` as the instance of a class read, `C.a`, which has to give an `A` too

```py
class WrongOnTheClass(A):
    @overload
    # snapshot: invalid-descriptor-override
    def __get__(self, instance: None, owner: type) -> int: ...
    @overload
    def __get__(self, instance: object, owner: type) -> A: ...
    def __get__(self, instance: object, owner: type) -> A | int:
        return self
```

```snapshot
error[invalid-descriptor-override]: `WrongOnTheClass.__get__` returns `int` for a read through a class, which is not assignable to `A`
  --> src/mdtest_snippet.py:16:9
   |
16 |     def __get__(self, instance: None, owner: type) -> int: ...
   |         ^^^^^^^
   |
  ::: src/mdtest_snippet.py:4:7
   |
 4 | class A: ...
   |       - `A` has no `__get__`
info: reading a class attribute typed `A` gives the value it holds, but for a value of class `WrongOnTheClass` it gives what `__get__` returns
```

an overload for one receiver answers before the one that takes any

```py
class WrongForModel(A):
    @overload
    # snapshot: invalid-descriptor-override
    def __get__(self, instance: Model, owner: type) -> int: ...
    @overload
    def __get__(self, instance: object, owner: type) -> A: ...
    def __get__(self, instance: object, owner: type) -> A | int:
        return self

class WrongForOwner(A):
    @overload
    def __get__(self, instance: object, owner: type[Model]) -> int: ...  # error: [invalid-descriptor-override]
    @overload
    def __get__(self, instance: object, owner: type) -> A: ...
    def __get__(self, instance: object, owner: type) -> A | int:
        return self

class LastOneWrong(A):
    @overload
    def __get__(self, instance: None, owner: type) -> Self: ...
    @overload
    def __get__(self, instance: object, owner: type) -> int: ...  # error: [invalid-descriptor-override]
    def __get__(self, instance: object, owner: type) -> Self | int:
        return self
```

```snapshot
error[invalid-descriptor-override]: `WrongForModel.__get__` returns `int` for a read through `Model`, which is not assignable to `A`
  --> src/mdtest_snippet.py:24:9
   |
24 |     def __get__(self, instance: Model, owner: type) -> int: ...
   |         ^^^^^^^
   |
  ::: src/mdtest_snippet.py:4:7
   |
 4 | class A: ...
   |       - `A` has no `__get__`
info: reading a class attribute typed `A` gives the value it holds, but for a value of class `WrongForModel` it gives what `__get__` returns
```

an overload is held to the widest read it takes, so a type variable stands for its bound

```py
from typing import Any

class WrongForBound(A):
    @overload
    # error: [invalid-descriptor-override] "returns `int` for a read through `Model`"
    def __get__[M: Model](self, instance: M, owner: type[M]) -> int: ...
    @overload
    def __get__(self, instance: object, owner: type) -> A: ...
    def __get__(self, instance: object, owner: type) -> A | int:
        return self

class WrongForGradual(A):
    @overload
    def __get__(self, instance: dict[str, Any], owner: type) -> int: ...  # error: [invalid-descriptor-override]
    @overload
    def __get__(self, instance: object, owner: type) -> A: ...
    def __get__(self, instance: object, owner: type) -> A | int:
        return self
```

one that no read reaches is not reported: an earlier overload takes them all, or it asks for an
owner of `None`, where python always passes a class

```py
class Shadowed(A):
    @overload
    def __get__(self, instance: Model | None, owner: type) -> A: ...
    @overload
    def __get__(self, instance: None, owner: type) -> int: ...  # ok
    @overload
    def __get__(self, instance: object, owner: type) -> A: ...
    def __get__(self, instance: object, owner: type) -> A | int:
        return self

class NoOwner(A):
    @overload
    def __get__(self, instance: None, owner: None) -> None: ...  # ok
    @overload
    def __get__(self, instance: object, owner: type) -> A: ...
    def __get__(self, instance: object, owner: type | None) -> A | None:
        return self
```

and one for a specialization answers for the base that one has

```py
class Base[T]: ...

class Box[T](Base[T]):
    @overload
    def __get__(self: "Box[int]", instance: object, owner: type) -> Base[int]: ...  # ok
    @overload
    def __get__(self, instance: object, owner: type) -> Base[T]: ...
    def __get__(self, instance: object, owner: type) -> object:
        return self

class EitherBox[T](Base[T]):
    @overload
    # error: [invalid-descriptor-override] "which is not assignable to `Base[int]`"
    def __get__(self: "EitherBox[int] | EitherBox[str]", instance: object, owner: type) -> Base[int] | Base[str]: ...
    @overload
    def __get__(self, instance: object, owner: type) -> Base[T]: ...
    def __get__(self, instance: object, owner: type) -> object:
        return self

class WrongBox[T](Base[T]):
    @overload
    # error: [invalid-descriptor-override]
    def __get__(self: "WrongBox[int]", instance: object, owner: type) -> int: ...
    @overload
    def __get__(self, instance: object, owner: type) -> Base[T]: ...
    def __get__(self, instance: object, owner: type) -> object:
        return self
```

## `object` is not a base that is checked

every value is an `object`, so any return is one. a `__get__` is free to name the class it is read
from

```py
class Model: ...

class Field:
    def __get__(self, instance: Model, owner: type[Model]) -> int:
        return 1

class Explicit(object):
    def __get__(self, instance: Model, owner: type[Model]) -> int:
        return 1
```

## `ABC` is a base that is checked

an attribute typed `ABC` promises an `ABC`. a class made abstract by its metaclass has no base but
`object`

```py
from abc import ABC, ABCMeta

class Field(ABC):
    def __get__(self, instance: object, owner: type) -> int:  # error: [invalid-descriptor-override]
        return 1

class Column(metaclass=ABCMeta):
    def __get__(self, instance: object, owner: type) -> int:  # ok
        return 1
```

## An `abstract class` has no base

```by
abstract class Field:
    abstract def name(self) -> str

    def __get__(self, instance: object, owner: type) -> int:  # ok
        return 1
```

## Nothing is checked under `ty-compatible`

```toml
type-checking-preset = "ty-compatible"
```

```py
from abc import ABC

class Field(ABC):
    def __get__(self, instance: object, owner: type) -> int:  # ok
        return 1
```

## Several bases

a `__get__` is held to each base that has none, whether the class defines it or has it from another
base

```py
class Field:
    def __get__(self, instance: object, owner: type) -> int:
        return 1

class A: ...
class B: ...

# snapshot: invalid-descriptor-override
class Inherited(Field, A): ...

class Own(A, B):
    def __get__(self, instance: object, owner: type) -> A:  # error: [invalid-descriptor-override]
        return A()
```

```snapshot
error[invalid-descriptor-override]: `Inherited.__get__` returns `int`, which is not assignable to `A`
 --> src/mdtest_snippet.py:9:7
  |
9 | class Inherited(Field, A): ...
  |       ^^^^^^^^^^^^^^^^^^^
  |
 ::: src/mdtest_snippet.py:5:7
  |
5 | class A: ...
  |       - `A` has no `__get__`
info: reading a class attribute typed `A` gives the value it holds, but for a value of class `Inherited` it gives what `__get__` returns
```

## Generic bases

```py
class Box[T]: ...

class SameBox[T](Box[T]):
    def __get__(self, instance: object, owner: type) -> Box[T]:
        return self

class IntBox(Box[int]):
    def __get__(self, instance: object, owner: type) -> Box[str]:  # error: [invalid-descriptor-override]
        return Box()

class Unbox[T](Box[T]):
    def __get__(self, instance: object, owner: type) -> T:  # error: [invalid-descriptor-override]
        raise NotImplementedError

class Field[T]:
    def __get__(self, instance: object, owner: type) -> T:  # ok: `Generic` is not a class
        raise NotImplementedError
```

## Gradual types

a base that may have a `__get__` of its own isn't one that has none

```py
from typing import Any, Self, overload
from unknown import Base  # error: [import-not-found]

class A: ...

class DynamicBase(Base):
    def __get__(self, instance: object, owner: type) -> int:
        return 1

class ReturnsAny(A):
    def __get__(self, instance: Any, owner: Any) -> Any:
        return 1
```

a type variable bound by `Any` may be what the base is

```py
class BoundByAny[T: Any](A):
    @overload
    def __get__(self, instance: None, owner: type) -> Self: ...
    @overload
    def __get__(self, instance: object, owner: type) -> T: ...  # ok
    def __get__(self, instance: object, owner: type) -> object:
        return self
```

anything overrides a `__get__` that returns `Any`, so one over it is held to the ancestor behind it

```py
class OverAny(ReturnsAny):
    def __get__(self, instance: Any, owner: Any) -> int:  # error: [invalid-descriptor-override]
        return 1

class ListOfAny(list[Any]):
    def __get__(self, instance: object, owner: type) -> list[Any]:
        return self

# no `invalid-descriptor-override`: what overrides `ListOfAny.__get__` returns a `list` already
class OverListOfAny(ListOfAny):
    def __get__(self, instance: object, owner: type) -> int:  # error: [incompatible-method-override]
        return 1

class MayHaveOne(A, Base): ...

class OverDynamic(MayHaveOne):
    def __get__(self, instance: object, owner: type) -> int:  # error: [invalid-descriptor-override]
        return 1
```

## An attribute that isn't a `def`

```py
from typing import Callable

def get(self: object, instance: object, owner: type) -> int:
    return 1

class A: ...

class B(A):
    __get__ = get  # error: [invalid-descriptor-override]
```

## Other definitions

```py
from typing import Protocol, NamedTuple
from dataclasses import dataclass

def flag() -> bool:
    return True

class A: ...

class Conditional(A):
    if flag():
        def __get__(self, instance: object, owner: type) -> int:  # error: [invalid-descriptor-override]
            return 1

class EitherBranch(A):  # error: [invalid-descriptor-override]
    if flag():
        def __get__(self, instance: object, owner: type) -> A:
            return self

    else:
        def __get__(self, instance: object, owner: type) -> int:
            return 1

class HasX(Protocol):
    x: int

class Implements(HasX):
    def __get__(self, instance: object, owner: type) -> int:  # error: [invalid-descriptor-override]
        return 1

class Point(NamedTuple):
    x: int

    def __get__(self, instance: object, owner: type) -> int:  # error: [invalid-descriptor-override]
        return 1

@dataclass
class Data(A):
    x: int

    def __get__(self, instance: object, owner: type) -> A:  # ok
        return self

class Unannotated(A):
    def __get__(self, instance, owner=None):  # ok
        return self
```

python calls the `__get__` it finds on the class without binding it, so a static one is handed the
value too

```py
class Static(A):
    @staticmethod
    def __get__(instance: object, owner: type) -> A:  # error: [invalid-descriptor-override]
        return A()
```

## A metaclass's `__get__`

a class is read through its metaclass's `__get__`, which changes what a `type[A]` attribute gives

```py
class Meta(type):
    def __get__(cls, instance: object, owner: type) -> type:
        return int

class A: ...

# snapshot: invalid-descriptor-override
class ViaMeta(A, metaclass=Meta): ...
class Inherits(ViaMeta): ...  # ok: reported for `ViaMeta`
class NoBase(metaclass=Meta): ...  # ok
```

```snapshot
error[invalid-descriptor-override]: the `__get__` of `ViaMeta`'s metaclass returns `type`, which is not assignable to `type[A]`
 --> src/mdtest_snippet.py:8:7
  |
5 | class A: ...
  |       - the metaclass of `A` has no `__get__`
6 |
7 | # snapshot: invalid-descriptor-override
8 | class ViaMeta(A, metaclass=Meta): ...
  |       ^^^^^^^^^^^^^^^^^^^^^^^^^^
info: reading a class attribute typed `type[A]` gives the value it holds, but for the class `ViaMeta` it gives what `__get__` returns
```

## Basedpython

```by
class A

class B(A):
    def __get__(self, instance: object, owner: type) -> int:  # error: [invalid-descriptor-override]
        return 1
```
