## What it does

Checks for direct instantiation of protocol classes, classes with unimplemented abstract methods,
and classes declared abstract with `@basedpython_extensions.abstract` or basedpython's `abstract`
keyword.

## Why is this bad?

Abstract methods describe behavior that a subclass must implement before it can be instantiated.
Classes using `ABCMeta` enforce this at runtime. ty also checks classes without `ABCMeta` and
rejects direct instantiation of protocols. A class declared abstract is meant to be constructed only
through its subclasses, even when it has no abstract method.

## Examples

```python
from abc import ABC, abstractmethod


class Abstract(ABC):
    @abstractmethod
    def method(self) -> int: ...


# `method` has not been implemented.
Abstract()  # error


class Concrete(Abstract):
    def method(self) -> int:
        return 42


Concrete()  # OK
```

```python
from typing import Protocol


class HasName(Protocol):
    name: str


HasName()  # error
```

## Classes declared abstract

```by
abstract class Shape:
    name: str = "shape"

class Square(Shape)

Shape()  # error
Square()  # OK
```
