# anonymous named tuple types

a named tuple type can be written inline, without declaring a `NamedTuple` class:

```by
def swap(p: (name: str, age: int)) -> (name: str, age: int):
    return (p.name.upper(), p.age + 1)

def main():
    let point = (name="ada", age=36)
    print(point.name, point.age)
```

at runtime the value is an instance of a `NamedTuple` subclass, so field access by
name and the `NamedTuple` methods (`._asdict()`, `._replace()`) work

## syntax

there is a type form and a value form:

```by
# type form: in annotation positions
def foo(x: (name: str, age: int)) -> (name: str, age: int):
    return ("asdf", 1)

a = (name: str, age: int)  # type alias

# value form: construct a named tuple inline
b = (name="asdf", age=20)
```

each type-form field is `name: type`; each value-form field is `name=expr`.
fields are comma-separated, and a trailing comma is allowed. a parenthesized
tuple is an anonymous named tuple when any of its elements is named, so
positional fields can come before a named one:

```by
a = (1, name="a")             # value form: positional first, named second
b: (int, name: str) = (1, "a")  # type form: positional first, named second
```

positional fields are valid in both forms. they are named `arg0`, `arg1` and so on
by position, so `a[0]` and `a.arg0` read the same field

transpiling fails when two fields have the same name, as in `(name=1, name=2)`, or
when a named field has the name of a positional one, as in `(1, arg0=2)`

a tuple cannot mix `:` and `=`

## plain tuples where one is expected

a plain tuple literal written where an anonymous named tuple is expected is constructed as one, so its
fields can be read by name at runtime:

```by
def take(p: (name: str, age: int)) -> str:
    return p.name

take(("ada", 36))
```

transpiles to:

```python
def take(p: _AnonNamedTuple_xxx) -> str:
    return p.name

take(_AnonNamedTuple_xxx("ada", 36))
```

this applies wherever a literal has an expected type:

```by
type P = (name: str, age: int)

def make() -> P:
    return ("ada", 36)                    # a return, through an alias or not

def greet(p: P = ("bob", 1)): ...         # a default
def each(*ps: P): ...

greet(p=("cy", 2))                        # a keyword argument
each(("dee", 3), ("eve", 4))              # each element of `*args`

people: list[P] = [("fay", 5)]            # an element of a collection literal
people.append(("gus", 6))                 # an argument of a method call
by_name: dict[str, list[P]] = {"h": [("hal", 7)]}  # at any depth

class Team:
    var lead: P = ("ivy", 8)              # an attribute's default

team = Team()
team.lead = ("jo", 9)                     # a write to an attribute, or to a property
                                          # whose setter takes a `P`
```

a `yield` in a generator typed `Iterator[P]` is constructed the same way. nested literals are
constructed too: `((1, 2), "a")` passed as `(point: (x: int, y: int), label: str)` builds both classes

only a literal is constructed:

- a variable holding a plain tuple is not assignable to an anonymous named tuple
- a named tuple passed where a plain `tuple` is expected is unchanged
- a literal of the wrong length, or with elements of the wrong type, is an error

### several expected shapes

when the expected type is a union, the literal is constructed as the one anonymous named tuple that
accepts it: one with as many fields as the literal has elements, whose field types accept them

```by
a: (age: int) | None = (36,)              # constructed as `(age: int)`
b: (age: int) | (name: str) = ("ada",)    # constructed as `(name: str)`
```

a literal that more than one of them accepts is an error (`ambiguous-conversion`), because the choice
decides the names of the fields. use the value form to name them:

```by
c: (age: int) | (year: int) = (36,)       # error: [ambiguous-conversion]
d: (age: int) | (year: int) = (age=36)    # fine
```

an anonymous named tuple whose fields don't accept the literal is passed over, and the literal is
checked against the rest of the expected type as a plain tuple:

```by
e: (a: list[int]) | tuple[list[object]] = ([1, "s"],)   # a plain tuple
```

an anonymous named tuple is a subtype of the plain tuple of its field types, so a union of the two is
the plain tuple, and a literal there stays one:

```by
f: (age: int) | tuple[int] = (36,)        # the expected type is `tuple[int]`: a plain tuple
```

when an object's type is a union, a literal assigned to one of its attributes has to build the same
anonymous named tuple for every member of the union. otherwise it is an error (`invalid-assignment`)

### `.py` files

in a `.py` file a tuple literal is never converted. passing one where a `.by` module expects an
anonymous named tuple is an error (`invalid-argument-type`). bind the type to a name in the `.by`
module and construct the value with it:

```by
# shapes.by
Point = (x: int, y: int)

def norm(p: (x: int, y: int)) -> int:
    return p.x * p.x + p.y * p.y
```

```python
# main.py
from shapes import Point, norm

norm((3, 4))         # error: [invalid-argument-type]
norm(Point(3, 4))    # fine
```

## semantics

an anonymous named tuple transpiles to a `typing.NamedTuple` subclass:

```python
class _Anon(NamedTuple):
    name: str
    age: int
```

it is a subclass of the heterogeneous `tuple[str, int]`, so it can be used anywhere that tuple
type is expected

the class is written at the top of the module. a field whose type is defined or imported by the module
is annotated with a string, which `typing.get_type_hints` can resolve once the module has run:

```by
class Point: ...

a: (origin: Point, label: str)
```

```python
class _Anon(NamedTuple):
    origin: "Point"
    label: str
```

## structural identity

two anonymous named tuples with the same field names and types, in the same order,
are the same class:

```by
a: (name: str, age: int)
b: (name: str, age: int)  # the same class as `a`
c: (label: int, count: str)  # a different class
```

`(name: str, age: int)` and `(label: str, age: int)` are different classes, although
their field types are the same

## limitations

- fields cannot have defaults. declare a `NamedTuple` class for that
