# descriptor overrides

a subclass that adds a `__get__` has to return a value of its base, or it is
`invalid-descriptor-override`

```by
class A:
    size: int = 1

class B(A):
    def __get__(self, instance: object, owner: type) -> int:  # error: [invalid-descriptor-override]
        return 1

class C:
    a: A = B()

C().a.size  # AttributeError: 'int' object has no attribute 'size'
```

## why

python looks for a `__get__` on the class of a value stored in a class, and where it finds one,
reading the attribute gives what `__get__` returns. so `C.a` holds a `B`, which is an `A` as the
declaration says, but reading it gives an `int`. nothing is wrong with the declaration, and the code
reading `a` can't see that a `B` is there

so a class that defines no `__get__` is treated as having one that returns the value itself, and a
subclass's `__get__` overrides it

## what a `__get__` may do

over a base without one, a `__get__` has to:

- return a value of the base's type, for a read through an instance and through the class
- accept any instance. an attribute typed `A` can be in any class, so `instance: Model` is an error

```by
class Model
class A

class ForModel(A):
    def __get__(self, instance: Model?, owner: type) -> A: return self  # error: [invalid-descriptor-override]

class Lazy(A):
    def __get__(self, instance: object, owner: type) -> A: return self  # ok
```

a class with no base but `object` can return anything and name the class it is read from. a
`__get__` over a base's own `__get__` is checked as any override is. where that one returns `Any`, it
is also held to the bases behind it that have none

## several bases

a `__get__` is held to each base that has none, even where the class has it from another base

```by
class Field:
    def __get__(self, instance: object, owner: type) -> int: return 1

class A

class Both(Field, A)  # error: [invalid-descriptor-override]
```

## metaclasses

a class stored in an attribute is read through its metaclass's `__get__`, so a metaclass that has
one is held to a base whose metaclass has none

```by
class Meta(type):
    def __get__(cls, instance: object, owner: type) -> type: return int

class A

class B(A, metaclass=Meta)  # error: [invalid-descriptor-override]

class C:
    a: type[A] = B  # `C().a` is whatever `Meta.__get__` returns
```

## abstract classes

an `abstract class` has no base but `object`, so its `__get__` can return anything. `ABC` is a base
like any other, so a descriptor that inherits it is held to it

```by
from abc import ABC

abstract class Column:
    def __get__(self, instance: object, owner: type) -> int: return 1  # ok

class Field(ABC):
    def __get__(self, instance: object, owner: type) -> int: return 1  # error: [invalid-descriptor-override]
```

in a `.py` file, `metaclass=ABCMeta` makes a class abstract without the base

## what isn't checked

a class that matches a protocol without inheriting from it isn't held to it, and neither is one made
by a call to `type`
