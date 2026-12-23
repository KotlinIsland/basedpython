# based enums

an `enum class` declares a type with a fixed set of variants. a variant can have fields:

```by
enum class Shape:
    case Circle(radius: float)
    case Rectangle(width: float, height: float)

    def area(self) -> float:
        return match self:
            case Shape.Circle(r): 3.14 * r * r
            case Shape.Rectangle(w, h): w * h

print(Shape.Circle(2.0).area())  # 12.56
```

## variants

variants are declared with `case`. one `case` line can declare several, separated by commas:

```by
enum class Color:
    case Red, Green, Blue
```

there are three forms, which can be mixed in one enum:

| form       | declaration                  | value                                             |
| ---------- | ---------------------------- | ------------------------------------------------- |
| unit       | `case Point`                 | `Shape.Point` is the only value                   |
| positional | `case Circle(float)`         | `Shape.Circle(1.0)`                               |
| named      | `case Circle(radius: float)` | `Shape.Circle(1.0)` or `Shape.Circle(radius=1.0)` |

named fields are attributes of the value, and can have defaults, as in
`case Polygon(sides: int, closed: bool = True)`. fields with a default come last

a variant is written with the name of the enum, inside the enum body too. where the expected
type is the enum, the name can be left out, as in `s: Shape = Circle(2.0)`. see
[context-sensitive resolution](context-sensitive-resolution.md)

## generic and recursive enums

```by
enum class Tree[T]:
    case Leaf
    case Node(T, Tree[T], Tree[T])

    def depth(self) -> int:
        return match self:
            case Tree.Leaf: 0
            case Tree.Node(_, l, r): 1 + max(l.depth(), r.depth())
```

type parameters can have bounds and constraints, as in `enum class E[T: Hashable]` and
`enum class E[T in (int, str)]`

## methods and other members

the body can contain anything that a class body can: methods, class methods, static methods,
properties, nested classes and constants. they are available on every variant

to declare a method for one variant, annotate `self`:
`def diameter(self: Shape.Circle) -> float`

## pattern matching

for a `Shape` that also has `Point` and `Polygon(sides: int, closed: bool = True)`:

```by
match shape:
    case Shape.Circle(r): ...
    case Shape.Rectangle(w, h): ...
    case Shape.Point: ...
    case Shape.Polygon(sides=s, closed=True): ...
    case Shape.Polygon(sides=s, closed=c): ...
```

a `match` used as an [expression](statement-expressions.md) has to cover every variant, or have
a `case _`. otherwise it is an error (`non-exhaustive-statement-expression`)

a `match` statement does not have to. a function that returns from every case, and misses a
variant, gets the usual error for a function that can return `None` (`invalid-implicit-return`)

see also [`if let`](if-let.md) and [destructuring](destructuring.md)

## a variant as a type

a variant can be used as a type:

```by
def double_radius(c: Shape.Circle) -> Shape.Circle:
    return Shape.Circle(c.radius * 2)
```

`Shape.Circle` is a subtype of `Shape`. a variant cannot be subclassed
(`subclass-of-final-class`)

`x is Shape.Circle` [tests](identity-swap.md) whether `x` is a `Circle`, and `x is Shape.Point`
whether it is the `Point` value

## equality, hashing and `repr`

variants with fields are immutable. two are equal when they are the same variant and their
fields are equal, and one can be hashed when its fields can be. `repr` gives
`Shape.Circle(radius=2.0)`, and `Point` for a unit variant

copying or unpickling a unit variant gives the same object

## transpilation

an enum with only unit variants transpiles to a python `Enum`:

```python
from enum import Enum, auto

class Color(Enum):
    Red = auto()
    Green = auto()
    Blue = auto()
```

so it can be iterated, and its variants have a `name` and a `value`. `Color.Green.value` is `2`

any other enum transpiles to a class with a subclass for each variant. so does an enum of unit
variants whose body assigns a constant, such as `MAX = 10`, because python's `Enum` would make
the constant a member. these enums cannot be iterated

```python
class Shape:
    def area(self) -> float: ...

@final
@dataclass(frozen=True, slots=True)
class _Shape_Circle(Shape):
    radius: JustFloat

Shape.Circle = _Shape_Circle

class _Shape_Point(Shape): ...

Shape.Point = _Shape_Point()
```
