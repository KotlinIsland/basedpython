# refactorings

[the language server](editor.md) rewrites code without changing what it does. extracting the selected
`radius ** 2` into a variable:

```by
def area(radius: float) -> float:
    return 3.14 * radius ** 2
```

gives:

```by
def area(radius: float) -> float:
    square = radius ** 2
    return 3.14 * square
```

a refactoring keeps the behaviour of the program, or it is refused with the reason. an editor may leave
a refused one out of its menu instead of showing why. those marked *plugin* need
[the PyCharm and IntelliJ plugin](intellij-plugin.md)

| refactoring                                   | where                                                                 |
| --------------------------------------------- | --------------------------------------------------------------------- |
| inline variable                               | a variable that is assigned once, on the assignment or any read of it |
| extract variable                              | a selected expression, or one around the caret                        |
| introduce constant                            | an expression made of literals. it moves to the top of the module     |
| introduce parameter                           | an expression made of literals, in a function                         |
| introduce attribute                           | an expression in a method                                             |
| extract function                              | selected statements. from a method, they become a method              |
| add return annotation                         | a `def` without a return type                                         |
| convert to or from `data class`               | the header of a class, in `.by` files                                 |
| put on separate lines or one line             | a list of arguments, parameters or elements                           |
| invert `if`                                   | an `if` with an `else`                                                |
| apply De Morgan's law                         | an `and` or `or`                                                      |
| convert quotes                                | a string or bytes literal                                             |
| convert loop to comprehension                 | a loop that fills an empty list, set or dict                          |
| invert boolean                                | a boolean variable or parameter, or a function that returns `bool`    |
| move (*plugin*)                               | a function, class or variable at the top level of a module            |
| pull members up, push members down (*plugin*) | the members of a class                                                |
| extract superclass (*plugin*)                 | the members of a class                                                |
| change signature (*plugin*)                   | a function or method                                                  |
| unwrap or remove (*plugin*)                   | a block or a clause of one                                            |

## inline and extract

inlining adds parentheses only where they are needed. inlining `square` here writes
`math.pi * radius ** 2`:

```python
import math

def area(radius: float) -> float:
    square = radius ** 2
    return math.pi * square
```

these are refused when moving the expression could change what the program does:

- inlining: a value that could have changed or has effects is only inlined into a single read in the
    next statement. arithmetic and comparisons on literals and on `final` numbers and strings can be
    inlined anywhere
- extracting a variable: an expression that runs more than once or not always, such as a loop's
    condition, the right side of an `and` or the body of a lambda, or one that runs after something
    with effects
- introducing a constant or parameter: anything but literals and operations on them that cannot raise
- introducing an attribute: a class with `__slots__`, a frozen data class, an enum, a named tuple, a
    protocol or a `TypedDict`, and static, class and decorated methods
- extracting a function: statements that contain `return`, `yield`, `global`, `nonlocal` or `del`,
    a `break` or `continue` of a loop outside them, or a variable that is not assigned on every path

part of a chain can be extracted when grouping it differently gives the same result: `b + c` of
`a + b + c` for integers and strings, but not for floats

## rewrites

```python
# before
out = []
for i in items:
    if i > 1:
        out.append(i * 2)

# after converting the loop to a comprehension
out = [i * 2 for i in items if i > 1]
```

```python
# before
if not a or b is None:
    first()
else:
    second()

# after inverting the `if`
if a and b is not None:
    second()
else:
    first()
```

- **add return annotation** is refused when part of the return type is unknown
- **to a data class** is refused for an enum, a class that is already a dataclass, one with its own
    `__slots__`, one with a method that assigns an attribute the class does not declare, and one that
    calls `super()` without arguments. **from a data class** is refused when a default is a
    `field(...)` call
- **separate lines or one line** is refused when the list contains a comment
- **invert `if`** is refused for an `if` with an `elif`. a comparison of floats becomes
    `not (x > 1)`, because `x <= 1` differs for `nan`
- **invert `if`** and **De Morgan's law** are refused when a comment in the condition would be lost.
    De Morgan's law is also refused when the value of the expression is used, unless it is a `bool`
- **convert quotes** is refused for a raw string that contains the new quote
- **loop to comprehension** is refused when the loop has an `else`, a `yield` or a comment that would
    be lost, reads the collection it fills, or is in a class body, and when the loop variable is used
    outside the loop

inverting a boolean renames it, and changes every use in the project to match:

```python
# before
ready = True
if ready and x:
    ready = check()
print(not ready)

# after
not_ready = False
if not not_ready and x:
    not_ready = not check()
print(not_ready)
```

it is refused for:

- attributes, methods and the parameters of methods
- values that are not a `bool`, and names that are unpacked into, augmented or used as a loop target
- a parameter that a call passes by position or unpacking
- a function that is `async`, a generator, defined twice, or used other than by calling it
- a name that is listed in `__all__`, imported under another name, or printed by `f"{name=}"`

## move

moving a definition takes its decorators and the comments above it along, adds the imports it needs,
and updates every reference in the project:

```python
# shapes/util.py
import math

RATE = 2

def area(r):
    return math.pi * r * r * RATE
```

```python
# shapes/geometry.py, after moving `area` into it
import math
from shapes.util import RATE

def area(r):
    return math.pi * r * r * RATE
```

it is refused when:

- the definition reads a private name of its module, such as `_SECRET`
- the two modules would import each other
- the target already has the name, or binds a name or builtin that the definition reads to something
    else
- the definition, or a name it reads, is bound more than once in the module
- the definition assigns a `global`, or reads `__name__` or `__file__`
- one module is `.by` and the other is python

## pull up, push down and extract a superclass

pulling up moves members, or a base class such as a mixin, to a superclass in the project. pushing down
copies members into each subclass that does not define them. `override` is added and removed where the
move requires it. extracting a superclass creates it from the chosen members:

```python
class Shape: ...

# before
class Square(Shape):
    SIDES = 4

    def area(self): ...
```

```python
class Shape: ...

# after extracting `SIDES` into `Polygon`
class Polygon(Shape):
    SIDES = 4


class Square(Polygon):
    def area(self): ...
```

| refused for           | when                                                                                                                                                    |
| --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| all three             | a `__private` member, or a method that reads `__class__`                                                                                                |
| pull up and push down | a member that could not move between the modules (see [move](#move))                                                                                    |
| pull up               | the member uses an attribute the superclass does not have, or the superclass already has the member                                                     |
| pull up               | another class would then inherit a different member, or no method resolution order would exist                                                          |
| pull up               | the member calls `super()` and the class has other bases                                                                                                |
| push down             | the member is used through the class itself, or nothing subclasses the class                                                                            |
| extract superclass    | a member uses an attribute that stays behind                                                                                                            |
| extract superclass    | a generic class, an enum, a `Protocol`, `NamedTuple` or `TypedDict`, a class with keywords other than `metaclass`, or an attribute of a decorated class |

## change signature

parameters can be added, removed, reordered, renamed, and given other kinds, defaults and annotations.
the function's name and return type can change too. every call in the project is rewritten:

```python
# `box(width, height=1, *, scale=1.0)` becomes `box(height, width, *, scale=1.0)`
box(2, 3)                    # box(3, 2)
box(2, height=3, scale=2.0)  # box(width=2, height=3, scale=2.0)
```

it is refused, with the file and line of the call where there is one, when:

- a call unpacks `*args` or `**kwargs` into the function, or the function is used without being called,
    unless every existing call stays valid
- a call would lose an argument that may have effects, or has nothing to pass for a new parameter
    without a default
- the body still reads a removed parameter, or already uses the name of a new one
- the method overrides another or is overridden
- the function is overloaded, defined more than once, or replaced by its decorator

## unwrap and remove

unwrapping replaces an `if`, `for`, `while`, `try` or `with` with one of its bodies. removing deletes an
`elif`, `else`, `except` or `finally`. unlike the other refactorings, these change what the program does.
they are refused when:

- a loop's body has a `break` or `continue`
- a `try` would be left without an `except` or `finally`
- the body of a `try` with a `finally` can `return`, `raise`, `break` or `continue`
