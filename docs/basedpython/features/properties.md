# properties

a `var` or `let` declaration in a class can have a `get` and a `set`:

```by
class Person:
    var age: int = 0
        get() = field
        set(value):
            assert value >= 0
            field = value
```

transpiles to:

```python
class Person:
    def __init__(self) -> None:
        self.__age: int = 0
    @property
    def age(self) -> int:
        return self.__age
    @age.setter
    def age(self, value: int) -> None:
        assert value >= 0
        self.__age = value
```

`field` is the stored value of the property

## declarations

| form                                | meaning                                       |
| ----------------------------------- | --------------------------------------------- |
| `var x: T = init`                   | an attribute                                  |
| `let x: T = init`                   | a read-only attribute                         |
| `var x: T = init` with `get`, `set` | a property                                    |
| `let x: T = init` with `get`        | a read-only property                          |
| `static let x: T` with `get`        | a [property of the class](#static-properties) |

without `get` and `set`, the declaration becomes a class attribute:

```by
class Point:
    let x: int = 0
    var y: int = 0
```

transpiles to:

```python
class Point:
    x: int = 0
    y: int = 0
```

so all instances share the value, as in python. a `var items: list[int] = []` is one list for every
instance

assigning to a `let` outside the class body or `__init__` is an error (`invalid-assignment`). a
subclass can declare the attribute again, with `let` or with `var`

## `get` and `set`

the accessors are written in an indented block below the declaration. the body of an accessor is
either an expression after `=`, or a block after `:`:

```by
class Temperature:
    var celsius: float = 0.0
        get() = field
        set(value):
            if value < -273.15:
                raise ValueError
            field = value
```

an accessor that is left out is generated:

| declaration                                                                      | property                      |
| -------------------------------------------------------------------------------- | ----------------------------- |
| `var` with `get` only                                                            | the setter assigns to `field` |
| `var` with `set` only                                                            | the getter returns `field`    |
| `var` or `let` with only a [`field` declaration](#a-separate-type-for-the-field) | the getter returns `field`    |
| `let` with `get` only                                                            | read-only                     |

a property whose accessors do not use `field` stores nothing, and cannot have an initial value:

```by
class Rect:
    var w: int = 0
    var h: int = 0
    let area: int
        get() = self.w * self.h
```

transpiles to:

```python
class Rect:
    w: int = 0
    h: int = 0
    @property
    def area(self) -> int:
        return self.w * self.h
```

outside of an accessor, `field` is an ordinary name

## leaving the type out

a property with an initial value takes its type from the value. here `count` is an `int`:

```by
class Counter:
    var count = 0
        get() = field
        set(value):
            assert value >= 0
            field = value
```

a `let` without an initial value has the type that `get` returns:

```by
class A:
    let a
        get() = 1

A().a  # `1`
```

a `var` needs a type or an initial value. an editor can show the inferred type as an
[inlay hint](editor.md)

## a separate type for the field

a `field` declaration in the block gives the stored value its own type and initial value:

```by
from collections.abc import Sequence

class Bag:
    let items: Sequence[int]
        field: list[int] = []
        get() = field
```

transpiles to:

```python
class Bag:
    def __init__(self) -> None:
        self.__items: list[int] = []
    @property
    def items(self) -> Sequence[int]:
        return self.__items
```

- it can be written as `field: T = init`, `field: T`, `late field: T` or `field = init`. without a
    type, the type comes from the initial value
- `get() = field` can be left out
- a `get` or `set` that is written has to use `field`
- only one of `field` and the property can have an initial value

### inside the class

inside the class that declares it, the property has the type of the field when it is read. outside,
and in subclasses, it has the declared type:

```by
class A:
    let a: object
        field = 1

    def f(self):
        reveal_type(self.a)  # int

def outside(x: A):
    reveal_type(x.a)  # object
```

so a method of `Bag` can call `self.items.append(1)`

this applies when the getter is left out or is `get() = field`. with any other getter, the property
has its declared type everywhere. assignments always use the declared type

## initial values

the initial value of a property is assigned in `__init__`, so every instance gets its own. a class
without an `__init__` gets one, which also runs the constructor the class inherits. in an existing
one the assignment comes first, after the parameters an [`init(...)`](init-method.md) declares

an initial value can use the names the class body can, such as another member declared above it. it
cannot use the parameters of the constructor. assign it in the constructor instead:

```by
class Greeting:
    init(self, who: str):
        self.message = f"hello, {who}"
    let message: str
```

an initial value cannot use `:=`, except inside a lambda. it also cannot read one name both as a member
of the class and, in a lambda or comprehension, as a name from outside the class. rename one of them:

```by
limit = 1

class Page:
    size = 3
    var rows: list[int] = [limit for _ in range(size)]
        get() = field
```

## modifiers

a property can have [modifiers](modifiers.md):

| basedpython                                | output                                       |
| ------------------------------------------ | -------------------------------------------- |
| `override var x: int = 0`                  | `@override` on the getter and setter         |
| `final var x: int = 0`                     | `@final` on the getter and setter            |
| `abstract let x: int` with `get() = field` | an abstract property. the body is not used   |
| `private var x: int = 0`                   | the property is `__x`, the field `__x_field` |
| `protected var x: int = 0`                 | the property is `_x`, the field `__x`        |

this table is for declarations with an accessor block. `abstract let x: int` without one is an
attribute, and a subclass does not have to implement it

### `private` and `protected`

```by
class A:
    private var x: int = 0
        get() = field
        set(value):
            field = value

    def bump(self):
        self.x = self.x + 1
```

transpiles to:

```python
class A:
    def __init__(self) -> None:
        self.__x_field: int = 0
    @property
    def __x(self) -> int:
        return self.__x_field
    @__x.setter
    def __x(self, value: int) -> None:
        self.__x_field = value

    def bump(self):
        self._A__x = self._A__x + 1
```

inside the class the property is used by its declared name, and an assignment calls the setter.
using it from outside is an error (`inaccessible-member`). so is using a `private` property from a
subclass. see [modifiers](visibility.md)

## static properties

`static let` declares a read-only property of the class. the getter can use `cls`:

```by
class Widget:
    static let label: str
        get() = cls.__name__

print(Widget.label)  # Widget
print(Widget().label)  # Widget
```

transpiles to:

```python
class Widget:
    @_by_static_property
    def label(cls) -> str:
        return cls.__name__
```

`_by_static_property` is a small descriptor that is added to the output. python cannot intercept an
assignment to an attribute of a class, so a static property cannot have a `set`, a `field` or an
initial value, and `static var` is an error

a static property can also be declared in an [extension](extensions.md)

## `late`

`late var` declares an attribute that is assigned later:

```by
class Loader:
    late var handle: str
```

transpiles to:

```python
class Loader:
    handle: str
```

its type is `str`, not `str?`. reading it before it is assigned raises `AttributeError`

`late` can also be used for the `field` of a property:

```by
from collections.abc import Sequence

class Bag:
    let items: Sequence[int]
        late field: list[int]
        get() = field
```

## errors

these are syntax errors:

- a `let` with a `set`
- a second `get`, `set` or `field` in a block
- an accessor block with `late let`, or with `late var` and an initial value
- an accessor block outside a class
- an accessor block with `class let` or `class var`. use `static let`
