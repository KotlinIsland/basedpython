# sealed classes

a `sealed` class can only be subclassed in its own workspace, so the type checker knows all of
its subclasses. a `match` that covers them is exhaustive:

```by
sealed class Shape
class Circle(Shape)
class Square(Shape)

def name(shape: Shape) -> str:
    return match shape:
        case Circle(): "circle"
        case Square(): "square"
```

`sealed` is a class modifier, written before `class` like `final` or `abstract`. the class
declarations above transpile to:

```python
class Shape: ...
Shape.__sealed_members__ = ()
class Circle(Shape): ...
Shape.__sealed_members__ += (Circle,)
class Square(Shape): ...
Shape.__sealed_members__ += (Square,)
```

## exhaustiveness

`if` and `isinstance` narrow a sealed class in the same way as `match`:

```by
sealed class Shape
class Circle(Shape)
class Square(Shape)

def f(shape: Shape):
    if isinstance(shape, Circle):
        reveal_type(shape)  # Circle
    elif isinstance(shape, Square):
        reveal_type(shape)  # Square & not Circle
    else:
        reveal_type(shape)  # Never
```

subclasses in other modules count, so adding one can make a `match` in another module
non-exhaustive

a sealed class cannot be instantiated, because the instance would not belong to any subclass:

```by
sealed class Shape

Shape()  # error: [not-callable] cannot instantiate sealed class `Shape`
```

this is not reported for `cls()` in a classmethod of the sealed class, or for `t()` where `t` is a
`type[Shape]`, because each could be a subclass. if one of them creates an instance of the sealed
class itself, a `match` expression over the subclasses raises a `TypeError`

## where a sealed class can be subclassed

a sealed class can be subclassed in any module of the workspace that defines it:

```by
# shapes.by
sealed class Shape

# circle.by
from shapes import Shape

class Circle(Shape): ...  # ok
```

the workspace of a class in your project is every module of the project. the workspace of a class
in a dependency is every module of the same top-level package. a subclass anywhere else is an error
(`subclass-of-sealed-class`):

```by
from some_dependency import Shape

class Circle(Shape): ...  # error: [subclass-of-sealed-class]
```

these are errors too:

- a subclass in a file that cannot be imported as a module, such as a script called `my-script.by`
- a subclass created with a call of `type`:
    `type("Triangle", (Shape,), {})`

## `__sealed_members__`

`__sealed_members__` is a tuple of the direct subclasses of a sealed class. a subclass of a
subclass is not in it

```by
sealed class Shape
class Circle(Shape)
class Square(Shape)

reveal_type(Shape.__sealed_members__)  # (*: type[Circle | Square])
```

a subclass is added when its class statement runs, so the tuple holds the subclasses that have been
defined so far, in that order. its type is therefore a tuple of any length. these subclasses are
missing from it:

- one in a branch that is not taken, or in a function that has not been called
- one in a module that has not been loaded. [imports are lazy](lazy-imports.md), so an imported
    module is loaded when something is first read from it
- one in a `.py` file. the type checker does count it

a subclass whose sealed class comes from another scope or module adds itself with a helper:

```by
# circle.by
from shapes import Shape as S

class Circle(S): ...
```

transpiles to:

```python
from shapes import Shape as S

class Circle(S): ...
_by_sealed_member(Circle)
```

a sealed class can also be declared in a function or in a class body:

```by
def make():
    sealed class Shape
    class Circle(Shape)
    class Square(Shape)
    return Shape

class Shapes:
    sealed class Shape
    class Circle(Shape)
```

transpiles to:

```python
def make():
    class Shape: ...
    Shape.__sealed_members__ = ()
    class Circle(Shape): ...
    Shape.__sealed_members__ += (Circle,)
    class Square(Shape): ...
    Shape.__sealed_members__ += (Square,)
    return Shape

class Shapes:
    class Shape: ...
    Shape.__sealed_members__ = ()
    class Circle(Shape): ...
    Shape.__sealed_members__ += (Circle,)
```

## limitations

- converting python back to basedpython does not restore the `sealed` keyword
- a class that is [compiled natively](compilation.md) cannot be subclassed from python outside the
    project
