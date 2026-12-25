# init method shorthand

`init` declares a constructor. a parameter with `let` or `var` is also assigned to an
attribute:

```by
class Point:
    init(let x: int, let y: int)
```

transpiles to:

```python
class Point:
    def __init__(self, x: int, y: int):
        self.x: int = x
        self.y: int = y
```

`self` can be written as the first parameter, or left out as here. `init` only has this meaning
in a class body, so `init(...)` elsewhere is a function call

## a body

the body is optional. the attributes are assigned before it runs:

```by
class Circle:
    init(let radius: float):
        self.area = 3.14 * radius * radius
```

## `let` parameter modifier

`let` creates a read-only attribute. it can only be assigned by the constructor:

```by
class A:
    init(let a: int)

A(1).a = 2  # error: [invalid-assignment]
```

`var` creates an attribute that can be assigned. a parameter with neither creates no attribute

this affects [variance](variance.md). a generic class that only stores a value in a `let`
attribute is covariant, and one with a `var` attribute is invariant:

```by
class Box[T]:
    init(let t: T)

def f(box: Box[int]):
    widened: Box[object] = box  # an error if `t` is a `var`
```

`let` and `var` can be used on positional-only and keyword-only parameters too, and on `*args`
and `**kwargs`, where the attribute is the tuple or the dict:

```by
class A:
    init(*let args: int, **let options: str)

A(1, 2).args  # (1, 2)
```

## visibility

`private`, `protected` or `public` before `let` or `var` sets the visibility of the attribute:

```by
class A:
    init(private var a: int)

    def get(self) -> int:
        return self.a
```

transpiles to:

```python
class A:
    def __init__(self, a: int):
        self.__a: int = a

    def get(self) -> int:
        return self._A__a
```

see [modifiers](visibility.md). a visibility modifier without `let` or
`var` is an error, and so is any other modifier on a parameter

a parameter of any other function creates no attribute, so `let`, `var` and the visibility
modifiers are errors there, including in a `__init__` written with `def`:

```by
def f(let a: int): ...  # error: [invalid-syntax]
```

## defaults

a default that is not a constant is [evaluated on every call](mutable-defaults.md), and a
required parameter can come after one with a default, as in any other function:

```by
class Fight:
    init(
        let seen: set[int] = set(),
        let last: int,
    )

Fight(last=1)
```

## modifiers

a modifier before `init` applies to the constructor:

```by
class A:
    final init(let a: int)
```

transpiles to:

```python
class A:
    @final
    def __init__(self, a: int):
        self.a: int = a
```

`static` and `class` are not allowed

## private constructors

a class with a `private init` can only be constructed in its own body, for example by a factory
method:

```by
class Id:
    private init(let raw: str)

    @classmethod
    def parse(cls, text: str) -> Id:
        return Id(text.strip())

Id("x")  # error: [private-constructor]
```

a subclass cannot construct it either. a subclass that inherits the private constructor cannot
be constructed at all, and one that declares its own `init` can

with `protected init`, subclasses can also construct the class:

```by
class Shape:
    protected init(let sides: int)

class Square(Shape):
    @classmethod
    def make(cls) -> Square:
        return Square(4)

Shape(3)  # error: [private-constructor]
```

calling a value of type `type[Id]` is allowed, because it could be a subclass with its own
constructor:

```by
def build(cls: type[Id]) -> Id:
    return cls("x")  # ok
```

the visibility of a constructor is checked by the type checker, and not at runtime. the method
is still called `__init__` in the output
