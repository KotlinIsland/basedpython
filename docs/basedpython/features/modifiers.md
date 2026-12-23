# modifiers and visibility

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

- `abstract` marks a class as a base class. a class with an `abstract def` that is not implemented
    cannot be instantiated (`abstract-class-instantiation`). `abstract` on a class without one does
    not prevent it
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
| `class let ORIGIN: P = P()` | `ORIGIN: Final[P] = P()`          |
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
used in a class body. a `class let` cannot be assigned again, and needs a value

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

## public and module exports

every name that a module defines is exported, unless it is `private` or starts with an
underscore. `public` can be written, and has no effect:

```by
def api(): ...
public def also_exported(): ...
private def helper(): ...

helper()
```

transpiles to:

```python
def api(): ...
def also_exported(): ...
def _helper(): ...

_helper()
__all__ = ["api", "also_exported"]
```

`export` is not a modifier for a declaration. `export def f()` is a syntax error. see
[module exports](export-imports.md)

### private module members

`private` works on a function, class, type alias or variable of a module. using it from another
module is an error:

| rule                  | reported for                              |
| --------------------- | ----------------------------------------- |
| `private-import`      | `from helpers import count`               |
| `inaccessible-member` | `helpers.count`                           |
| `private-export`      | listing `count` in the module's `__all__` |

the name starts with an underscore in the output, everywhere in the module. a name that already
starts with an underscore is kept. if the module already has a `_helper`, a private `helper`
becomes `_helper2`

`import count.sub` in a module with a private `count` is an error (`invalid-visibility`)

## private and protected

`private` and `protected` limit where a class member can be used:

```by
class Account:
    protected rate: float = 0.05
    init(private let balance: int)

    def interest(self) -> float:
        return self.balance * self.rate


class Savings(Account):
    def bonus(self) -> float:
        return self.rate * 2


def audit(account: Account) -> int:
    return account.balance  # error: [inaccessible-member]
```

| modifier    | can be used in               | name in the output |
| ----------- | ---------------------------- | ------------------ |
| `private`   | the class                    | `__name`           |
| `protected` | the class and its subclasses | `_name`            |

in the source, the member always has the name that it was declared with. python
[mangles](https://docs.python.org/3/reference/expressions.html#private-name-mangling) a name
that starts with two underscores, so outside of the declaration `self.balance` transpiles to
`self._Account__balance`

they can be used on:

- methods, attributes, nested classes and [properties](properties.md)
- [parameters of `init`](init-method.md), and [`init`](init-method.md#private-constructors)
    itself
- class variables:

```by
class Counter:
    private class var made: int = 0
    protected class let LIMIT: int = 3

    @classmethod
    def total(cls) -> int:
        return cls.made + cls.LIMIT
```

- type aliases:

```by
class Shape:
    private type Size = int | float

    width: Size = 1

    def area(self) -> Size:
        return self.width ** 2

def measure(shape: Shape) -> Shape.Size: ...  # error: [inaccessible-member]
```

the names in `__slots__`, `__match_args__` and class patterns such as `case Point(x=0)` are also
changed in the output

`protected` can only be used in a class. neither can be used on a variable in a function

private members are also used by [safe variance](safe-variance.md)

### visibility and inheritance

an override has to have the same visibility as the member that it overrides
(`invalid-override-visibility`):

```by
class A:
    def f(self) -> int:
        return 1

    protected def g(self) -> int:
        return 1


class B(A):
    private def f(self) -> int:  # error: `f` is public in `A`
        return 2

    def g(self) -> int:          # error: `g` is protected in `A`
        return 2
```

a `private` member is not inherited, so a subclass can declare an unrelated member with the same
name:

```by
class Base:
    private def step(self, n: int) -> int:
        return n


class Derived(Base):
    def step(self) -> str:
        return "x"
```

### where a visibility modifier cannot be used

these are errors (`invalid-visibility`):

- a field of a dataclass, named tuple or typed dict
- an enum member
- `private` on an abstract method
- a member whose name in the output is already used:

```by
class A:
    def _m(self) -> int:
        return 1

    protected def m(self) -> int:  # error: `_m` is taken
        return 2
```

on some names a visibility modifier has no effect, which is also an error
(`ineffective-private`):

- a dunder, other than `init`
- `protected` on a name that starts with two underscores
- `private` in a class whose name only has underscores

## a leading underscore means unused

in a `.by` file, a name that starts with an underscore is an unused name. using one is a warning
(`used-underscore-name`):

```by
def _parse(text: str) -> int:
    return int(text)

_parse("1")  # warning: [used-underscore-name]
```

remove the underscore, or use `private`:

```by
private def parse(text: str) -> int:
    return int(text)

parse("1")
```

for a class member, use `protected`. it keeps the name `_parse` in the output

the rule applies to variables, parameters, functions, classes, modules, imports, keyword
arguments and class members. it does not apply to:

- `_` and dunders
- a name that is declared in python or in a stub, such as `sys._getframe`
- an override of such a name, such as `_missing_` in an enum
- a member of a class that has a base that cannot be resolved
- a name that basedpython defines, such as `field` in a property, `_0` in an
    [enum](enums.md) variant, or the assignment of an [`init(let _x: int)`](init-method.md)

an alias counts as a name of its own. `from lib import helper as _helper` is reported where
`_helper` is used. `from helpers import _parse as parse` is reported at the import

python files are not checked. a file converted with
[`by transpile --reverse`](../cli-reference.md) keeps its names, so the names with an underscore
are reported after the conversion

## inlay hints

a method that overrides another one without `override` has an inlay hint. the hint links to the
class that it overrides:

```by
class B(A):
    ⟨override ⟩def f(self): ...
```

`__init__`, `__new__`, `__post_init__`, `__init_subclass__` and private methods have no hint
