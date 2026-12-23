# context-sensitive resolution

an enum member can be written without the enum's name where the expected type is
that enum:

```by
enum class Color:
    case Red, Green, Blue

a: Color = Red  # Color.Red
```

the qualified form, `Color.Red`, always works too

## where it applies

wherever an annotation, a parameter or a declared return type gives the expression an
expected type:

```by
enum class Color:
    case Red, Green, Blue

a: Color = Red                       # annotated assignment
b: Color | None = Green              # an optional (or wider) union
c: list[Color] = [Red, Blue]         # element position

def paint(colour: Color) -> None: ...

paint(Red)                           # argument

def favourite() -> Color:
    return Blue                      # return
```

a variant of a [based enum](enums.md) that has fields can be constructed the same way:

```by
enum class Shape:
    case Circle(radius: float)
    case Square(side: float)
    case Empty

s: Shape = Circle(2.0)
e: Shape = Empty
```

a comparison gives no expected type:

```by
enum class Color:
    case Red, Green

def f(c: Color) -> bool:
    return c == Red  # error: unresolved reference; write `Color.Red`
```

it works for the members of a python `enum.Enum` and the variants of a based enum. the
attributes of other classes have to be qualified

## the rules

- a variable or builtin of the same name takes precedence:

    ```by
    enum class Color:
        case Red, Green

    Red = 1
    a: Color = Red  # error: `Red` is the `int`, not `Color.Red`
    ```

    this includes a variable that is assigned later in the scope, in which case the use
    is reported as an unresolved reference. write `Color.Red` there

- when two enums in the expected type have a member of that name, it is not resolved:

    ```by
    enum class Color:
        case Red, Green

    enum class Paint:
        case Red, Blue

    a: Color | Paint = Red  # error: unresolved reference
    ```

- the enum has to be in scope under its own name. one imported under an alias, or
    through a module (`m.Color`), does not work:

    ```by
    from colours import Color as C

    a: C = Red     # error: unresolved reference
    b: C = C.Red   # always works
    ```

## match patterns

the expected type of a `case` pattern is the type of the subject, so a bare member
name matches that member. in python the same name would be a capture:

```by
enum class Color:
    case Red, Green, Blue

def describe(c: Color) -> str:
    match c:
        case Red:
            return "warm"
        case Green | Blue:
            return "cool"
```

the match is exhaustive, each case narrows its subject, and `Red` is not bound as a
variable. a bare name that is not a member is still a capture

a variant with fields is matched the same way:

```by
enum class Shape:
    case Circle(radius: float)
    case Square(side: float)

def area(s: Shape) -> float:
    match s:
        case Circle(r):
            return 3.14 * r * r
        case Square(a):
            return a * a
```

this applies to a name matched against the subject itself, including in `|`, `and` and
on the left of `as`. inside a class, sequence or mapping pattern a bare name is a
capture, as in python:

```by
def f(pair: tuple[Color, Color]) -> None:
    match pair:
        case [Red, second]: ...  # both are captures
```

in a `for` target, a `with` item, a parameter or a `let` without an `else`, a bare name
is always a capture

### a misspelled member

a name that is not a member captures every value. it is an error
(`invalid-match-pattern`) when it makes later cases unreachable, or when the alternatives
of a `|` bind different names:

```by
enum class Color:
    case Red, Green

def f(c: Color) -> int:
    match c:
        case nope:  # error: name capture `nope` makes remaining patterns unreachable
            return 1
        case Green:
            return 2
```

## transpiler output

the transpiled python has the qualified name:

```by
enum class Color:
    case Red, Green

a: Color = Red

def f(c: Color) -> int:
    match c:
        case Red:
            return 1
        case Green:
            return 2
```

transpiles to:

```python
from __future__ import annotations
from enum import Enum, auto
class Color(Enum):
    Red = auto()
    Green = auto()

a: Color = Color.Red

def f(c: Color) -> int:
    match c:
        case Color.Red:
            return 1
        case Color.Green:
            return 2
```
