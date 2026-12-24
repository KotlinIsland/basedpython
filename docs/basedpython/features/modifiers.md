# modifiers

classes, functions and assignments can have modifiers. they replace common decorators and
annotations:

```by
data class Point:
    x: int
    y: int

    override def __repr__(self) -> str:
        return f"({self.x}, {self.y})"

let ORIGIN = Point(0, 0)
```

transpiles to:

```python
from dataclasses import dataclass
from typing import Final, override

@dataclass(slots=True)
class Point:
    x: int
    y: int

    @override
    def __repr__(self) -> str:
        return f"({self.x}, {self.y})"

ORIGIN: Final = Point(0, 0)
```

## class modifiers

| basedpython             | python                                                |
| ----------------------- | ----------------------------------------------------- |
| `final class Foo`       | `@final` and `class Foo`                              |
| `abstract class Foo`    | `class Foo`                                           |
| `open class Foo`        | `class Foo`                                           |
| `data class Foo`        | `@dataclass(slots=True)` and `class Foo`              |
| `frozen data class Foo` | `@dataclass(frozen=True, slots=True)` and `class Foo` |
| `protocol Foo`          | `class Foo` with a [protocol base](#protocols)        |
| `sealed class Foo`      | `class Foo` with a list of its subclasses             |

- `abstract` marks a class as a base class. it cannot be instantiated, and neither can a subclass
    with an `abstract def` that is not implemented (`abstract-class-instantiation`). a `.py` file
    writes it as [`@abstract`](basedpython-extensions.md#abstract)
- `open` marks a class as meant to be subclassed
- neither `abstract` nor `open` changes the class at runtime
- a `sealed` class can only be subclassed in the same workspace. see [sealed classes](sealed-classes.md)
- `enum class` is a declaration of its own. see [enums](enums.md)

### data classes

`dataclass(slots=True)` needs python 3.10. for earlier versions, and for a class that uses
`super` or `__class__` before python 3.13, the output has a helper that adds the slots

the fields of a `frozen data class` are read-only, so the class is
[covariant](variance.md) in their types:

```by
frozen data class D[T]:
    t: T

d: D[object] = D[int](t=1)
```

a `data class` that is not frozen is invariant. the rule also applies to
`@dataclass(frozen=True)`, to a class with a `@dataclass_transform(frozen_default=True)` base,
to a frozen pydantic model, and to a pydantic field with `Field(frozen=True)`

### protocols

a `protocol` has a base class from basedpython, and not `typing.Protocol`:

- it has no metaclass, so a class that implements it can also have an ABC or an enum as a base
- `is` tests a value against each member of the protocol
- a `protocol` cannot extend a `typing` protocol, such as `Sized`, and a `typing` protocol
    cannot extend a `protocol` (`invalid-protocol`)
- other type checkers do not know the base

to use `typing.Protocol` in the output:

```toml
[tool.basedpython.lowering]
compatibility = true
```

`runtime_checkable` makes `isinstance` test a protocol only by the names of its members, and is
reported as a `runtime-checkable` warning. on a `protocol` it is an `invalid-argument-type`
error, unless `compatibility` is set

## function modifiers

| basedpython      | python                        |
| ---------------- | ----------------------------- |
| `final def m`    | `@final` and `def m`          |
| `abstract def m` | `@abstractmethod` and `def m` |
| `override def m` | `@override` and `def m`       |
| `static def m`   | `@staticmethod` and `def m`   |
| `class def m`    | `@classmethod` and `def m`    |
| `required init`  | `def __init__`                |

- `override` is imported from `typing` for python 3.12 and later, and from
    `typing_extensions` before that
- an `abstract def` without a body raises `NotImplementedError`
- `required` can only be used on a constructor. see [required init](required-init.md)

`final`, `override`, `static` and `class` can only be used on a method:

```by
static def helper()  # error: `static` is only a modifier on a method
```

### abstract methods in multiple inheritance

an `abstract def` can be implemented by a class that comes later in the bases:

```by
abstract class D:
    abstract def greet(self) -> str

class Impl:
    def greet(self) -> str:
        return "hi"

class E(D, Impl)

E().greet()  # "hi"
```

with python's `@abstractmethod`, `E` would be abstract. the implementation has to match the
signature of the abstract method (`incompatible-method-override`)

a method that the abstract class itself inherits is not an implementation. this includes the
methods of `object`:

```by
abstract class Named:
    abstract override def __str__(self) -> str

class Anonymous(Named)

Anonymous()  # error: [abstract-class-instantiation]
```

a method with `@abstractmethod`, and an `abstract def` in a stub, behave as in python

## variables

| basedpython                 | python                            |
| --------------------------- | --------------------------------- |
| `let MAX = 100`             | `MAX: Final = 100`                |
| `let x: int`                | `x: Final[int]`                   |
| `let x`                     | `x: Final`                        |
| `var x = 1`                 | `x = 1`                           |
| `var x: int = 1`            | `x: int = 1`                      |
| `var x: int`                | `x: int`                          |
| `class count = 0`           | `count: ClassVar = 0`             |
| `class var count: int`      | `count: ClassVar[int]`            |
| `class var count = 0`       | `count: ClassVar = 0`             |
| `class let ORIGIN: P = P()` | `ORIGIN: Final[P] = P()`          |
| `class let LIMIT = 1`       | `LIMIT: Final = 1`                |
| `newtype UserId = int`      | `UserId = NewType("UserId", int)` |

a variable that is declared in a block, such as the body of an `if`, only exists in that block.
see [block scoping](block-scoping.md)

### let

`let` declares a variable that cannot be assigned again. without a value, it has to be assigned
once later:

```by
let x: int
x = 1
x = 2  # error: [invalid-assignment]
```

in a class body, a `let` with both a type and a value has no `Final` in the output:
`let x: int = 1` transpiles to `x: int = 1`. the type checker still reports an assignment to it

### var

`var` declares a variable that can be assigned again:

```by
var count = 0
count = 1

var name: str = ""
name = 1  # error: [invalid-assignment]
```

- without a type, `var` does not restrict what can be assigned later
- `var x` without a type or a value is an error
- `var` and `let` on a parameter of `init` declare an attribute. see
    [init method](init-method.md)

### class variables

`class x = 0`, `class var` and `class let` declare a variable of the class. they can only be
used in a class body. a `class let` cannot be assigned again, and needs a value. a `class var`
needs a type or a value

### newtype

`newtype` declares a distinct type that is based on another one. in a class body, the name in
the output includes the class, as in `NewType("Config.UserId", int)`, so that pickle can find it

## assignment modifiers

`override`, `final override` and `abstract` can be used on an assignment. they are only used by
the type checker:

| basedpython            | python  |
| ---------------------- | ------- |
| `override x = 1`       | `x = 1` |
| `final override x = 1` | `x = 1` |
| `abstract x: T`        | `x: T`  |

`final x = 1` outside of a class is an error (`final-on-variable`). use `let`

## visibility

`public`, `private` and `protected` limit where a name can be used. see [visibility](visibility.md)

## inlay hints

a method that overrides another one without `override` has an inlay hint. the hint links to the
class that it overrides:

```by
class B(A):
    ⟨override ⟩def f(self): ...
```

`__init__`, `__new__`, `__post_init__`, `__init_subclass__` and private methods have no hint
