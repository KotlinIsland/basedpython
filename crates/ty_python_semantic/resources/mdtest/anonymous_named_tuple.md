# basedpython: anonymous named tuple type expressions

In basedpython, `(name: T, name: T, ...)` is sugar for an inline `typing.NamedTuple` subclass. ty
synthesizes a `NamedTuple` class per unique shape (matching the transpiler) so attribute access on
the named fields resolves to the field's declared type. Identity is shape-based: two structurally
identical anonymous named tuples in the same file resolve to the same class.

## Type-expression position

### As a parameter annotation — named field access

```by
def f(x: (name: str, age: int)) -> None:
    reveal_type(x.name)  # revealed: str
    reveal_type(x.age)  # revealed: int
```

### As a return annotation — field access on the returned value

```by
def g() -> (name: str, age: int):
    return ("asdf", 1)

reveal_type(g().name)  # revealed: str
reveal_type(g().age)  # revealed: int
```

### As a variable annotation

```by
def f(s: str, n: int) -> None:
    a: (name: str, age: int) = (s, n)
    reveal_type(a.name)  # revealed: str
    reveal_type(a.age)  # revealed: int
```

### Single-field anonymous named tuple

```by
def h(x: (only: int)) -> None:
    reveal_type(x.only)  # revealed: int
```

### Mixed positional and named type fields

```by
def f(x: (int, name: str)) -> None:
    # Positional fields get synthetic names `arg0`, `arg1`, ...
    reveal_type(x.arg0)  # revealed: int
    reveal_type(x.name)  # revealed: str
```

## Construction syntax

### Value-form construction infers field types from the values

```by
a = (name="asdf", age=20)
reveal_type(a.name)  # revealed: "asdf"
reveal_type(a.age)  # revealed: 20
```

### A value of any expression

```by
class Box:
    size: int = 3

box: Box? = Box()
count: int? = None
point = (x=box?.size, y=count ?? 2, z=(1, "a").1, w=(v=list[int?](), u=1), text="""
    a
      b
    """)
reveal_type(point.x)  # revealed: int
reveal_type(point.y)  # revealed: 2
reveal_type(point.z)  # revealed: "a"
assert point.x == 3
assert point.y == 2
assert point.z == "a"
assert point.w.v == []
assert point.text == "a\n  b"
```

### A field of a class python refuses to subscript

```by
type Shape = (n: map[int], m: int)
type Read = ((n: dict[str, zip[int]], m: int)) -> str

def total(shape: (n: map[int], m: int)) -> int:
    return sum(shape.n) + shape.m

assert total((map(int, ["1", "2"]), 3)) == 6

value = (n=map(int, ["1"]), m=list[map[int]]())
assert list(value.n) == [1]
```

### A field of a type python has no expression for

```by
def name() -> f"a{int}"?:
    return "a1"

def ratio(r: 1.0?):
    return (r=r, rs=[r], y=1)

value = (x=name(), xs=[name()], y=1)
assert value.x == "a1"
assert value.xs == ["a1"]
assert ratio(1.0).r == 1.0

def keyed(k: {"a": int}?):
    return (k=k, ks=[k], y=1)

assert keyed({"a": 1}).k == {"a": 1}

def checked(v: object):
    return (x=v cast? f"a{int}", y=1)

assert checked("a1").x == "a1"
assert checked("b").x is None
```

### Mixed positional and named value fields

```by
a = (1, name="a")
reveal_type(a.arg0)  # revealed: 1
reveal_type(a.name)  # revealed: "a"
```

### An expected shape wins over the literal one

Both spellings construct the one class the transpiler emits, whose fields carry the *declared* types
— so both take those types, and a `_replace` call the runtime accepts checks.

```by
type P = (name: str, age: int)

a: P = ("asdf", 1)
b: P = (name="asdf", age=1)

reveal_type(a)  # revealed: (name: str, age: int)
reveal_type(b)  # revealed: (name: str, age: int)
reveal_type(a._replace(name="x"))  # revealed: (name: str, age: int)
reveal_type(b._replace(name="x"))  # revealed: (name: str, age: int)
```

A value that does not fit the expected shape keeps its literal one, so the mismatch is still
reported against what was written:

```by
# error: [invalid-assignment] "Object of type `(name: 1, age: 1)` is not assignable to `(name: str, age: int)`"
c: (name: str, age: int) = (name=1, age=1)
```

## Assignability

### Plain tuple literal assigns to anonymous named tuple parameter

A plain tuple standing where an anonymous named tuple is expected is checked against its fields, and
is that named tuple, so its fields are read by name.

```by
def f(x: (name: str, age: int)) -> str:
    return x.name

f(("asdf", 1))
```

### Plain tuple literal returned from anonymous-named-tuple function

```by
def make() -> (name: str, age: int):
    return ("asdf", 1)
```

### Plain tuple literal assigns through an alias

The coercion follows what the annotation means, not how it is spelled, so an alias to an anonymous
named tuple accepts a plain tuple exactly as the written-out shape does — and the transpiler wraps
the literal at the same three sites either way.

```by
P = (name: str, age: int)

a: P = ("asdf", 1)
reveal_type(a)  # revealed: (name: str, age: int)
reveal_type(a.name)  # revealed: str
```

### Plain tuple literal assigns through a PEP 695 alias

```by
type P = (name: str, age: int)


def make() -> P:
    return ("asdf", 1)


a: P = ("asdf", 1)
b: P | None = ("asdf", 1)
reveal_type(a.age)  # revealed: int
```

### An alias still rejects a mismatched literal

```by
type P = (name: str, age: int)

# error: [invalid-assignment]
a: P = ("asdf", "not an int")
```

### Positional target field accepts named source field of compatible type

```by
a = (name = "asdf", age = 1)
b: (str, age: int) = a
```

### Named target field accepts positional source field of compatible type

```by
a = ("asdf", age = 1)
b: (name: str, age: int) = a
```

### Mismatched field name between named source and named target

```by
a = (other = "asdf", age = 1)
# error: [invalid-assignment]
b: (name: str, age: int) = a
```

### Mismatched field type

```by
a = (name = 1, age = 1)
# error: [invalid-assignment]
b: (name: str, age: int) = a
```

### Mismatched field count

```by
a = (name = "asdf",)
# error: [invalid-assignment]
b: (name: str, age: int) = a
```

### Diagnostic renders anonymous named tuple with surface syntax

```by
a = (name = 1, age = 1)
# error: [invalid-assignment] "Object of type `(name: 1, age: 1)` is not assignable to `(name: str, age: int)`"
b: (name: str, age: int) = a
```

## Inherited tuple members

### The tuple base keeps its element types

The synthesized class inherits from the *specialized* `tuple[int, int]`, so a member reached through
the base is specialized too — the same answer a written `NamedTuple` subclass gives.

```by
from typing import NamedTuple

class P(NamedTuple):
    x: int
    y: int

def f(a: P, b: (x: int, y: int)) -> None:
    reveal_type(a.__iter__)  # revealed: bound method P.__iter__() -> Iterator[int]
    reveal_type(b.__iter__)  # revealed: bound method (x: int, y: int).__iter__() -> Iterator[int]
    reveal_type(list(a))  # revealed: final list[int]
    reveal_type(list(b))  # revealed: final list[int]
    reveal_type(b[0])  # revealed: int
    # the concatenation widens for a written `NamedTuple` too, so the two forms still agree
    reveal_type(a + (1,))  # revealed: (*: int)
    reveal_type(b + (1,))  # revealed: (*: int)
```

### A mixed-type shape unions its element types

```by
def f(b: (name: str, age: int)) -> None:
    reveal_type(b.__iter__)  # revealed: bound method (name: str, age: int).__iter__() -> Iterator[str | int]
    reveal_type(list(b))  # revealed: final list[str | int]
```

## Structural identity

### Two identical shapes share a type

```by
a: (name: str, age: int) = ("a", 0)
b: (name: str, age: int) = ("b", 1)
b = a
```

## A field can mention a type parameter

```by
def first[T](x: T) -> (value: T, size: int):
    raise NotImplementedError

class Box[T]:
    pair: (value: T, size: int)

def value_of[T](pair: (value: T, size: int)) -> T:
    return pair.value

def f(text: str, box: Box[bytes]):
    reveal_type(first(text))  # revealed: (value: str, size: int)
    reveal_type(first(text).value)  # revealed: str
    reveal_type(first(text)[0])  # revealed: str
    reveal_type(box.pair)  # revealed: (value: bytes, size: int)
    reveal_type(value_of(box.pair))  # revealed: bytes

    found: (value: str, size: int) = first(text)  # ok
    # error: [invalid-assignment]
    wrong: (value: bytes, size: int) = first(text)
```

A literal given for such a parameter says what the type parameter is:

```by
class Holder[T]:
    def __init__(self, pair: (value: T, size: int)): ...

def value_of[T](pair: (value: T, size: int)) -> T:
    return pair.value

def swapped[A, B](pair: (a: A, b: B)) -> (B, A):
    return (pair.b, pair.a)

def of_list[T](pair: (value: list[T], size: int)) -> T:
    return pair.value[0]

def maybe[T](pair: (value: T, size: int) | None) -> T | None:
    return None if pair is None else pair.value

def made[T](make: () -> (value: T)) -> T:
    return make().value

reveal_type(value_of((value="q", size=1)))  # revealed: "q"
reveal_type(value_of(("q", 1)))  # revealed: "q"
reveal_type(swapped((a=1, b="x")))  # revealed: ("x", 1)
reveal_type(of_list((value=[1], size=2)))  # revealed: int
reveal_type(maybe((value="q", size=1)))  # revealed: "q" | None
reveal_type(made(lambda: (value=1)))  # revealed: int
reveal_type(Holder((value="q", size=1)))  # revealed: final Holder["q"]
```

## The value of a field is inferred from the type of the field

```toml
[analysis]
sound-types = true
```

```by
def last[T](pair: (values: list[T]), default: T) -> T:
    return pair.values[-1] if pair.values else default

def first[T](rows: list[(value: T, size: int)]) -> T | None:
    return rows[0].value if rows else None

reveal_type(last((values=[]), 1))  # revealed: int
reveal_type(first([]))  # revealed: None

empty: (values: list[int], size: int) = (values=[], size=0)  # ok
```

## The literals in a named tuple stay when it is put in a list

```by
def run(events: list[(kind: "add" | "remove", size: int)]): ...

def f():
    events = [(kind="add", size=1)]
    events.append((kind="remove", size=2))
    run(events)  # ok
```

## A named tuple can be recursive with other type arguments

```by
type Nested[T] = (value: T, next: Nested[list[T]] | None)
type NestedTuple[T] = (T, NestedTuple[list[T]] | None)

def value_of[T](nested: Nested[T]) -> T:
    return nested.value

def first_of[T](nested: NestedTuple[T]) -> T:
    return nested[0]

def f(nested: Nested[int], pair: NestedTuple[int]):
    reveal_type(value_of(nested))  # revealed: int
    reveal_type(first_of(pair))  # revealed: int
    # error: [invalid-assignment]
    wrong: Nested[str] = nested
```

The union that such an alias stands for can be given to a generic function too:

```by
type InAList[T] = list[InAList[(value: T)]] | T

def given[T](nested: InAList[T]) -> T:
    raise NotImplementedError

def g(nested: InAList[int]):
    reveal_type(given(nested))  # revealed: list[InAList[(value: int)]] | int
```

## Named tuples that are recursive with other type arguments can be compared and matched

```by
type Nested[T] = (value: T, next: Nested[list[T]] | None)
type NestedTuple[T] = (T, NestedTuple[list[T]] | None)

def compared(a: Nested[int], b: Nested[int], c: NestedTuple[int], d: NestedTuple[int]):
    reveal_type(a == b)  # revealed: bool
    reveal_type(a != b)  # revealed: bool
    reveal_type(c == d)  # revealed: bool

def matched(nested: Nested[int], pair: NestedTuple[int]):
    match nested:
        case (value, None):
            reveal_type(value)  # revealed: int
        case (_, (value, _)):
            reveal_type(value)  # revealed: list[int]
    match pair:
        case (value, None):
            reveal_type(value)  # revealed: int
        case (_, (value, _)):
            reveal_type(value)  # revealed: list[int]
```

## A named tuple the program makes is never anonymous

Only an anonymous named tuple form makes an anonymous named tuple. A `NamedTuple` class the program
makes itself is an ordinary named tuple whatever it is called, even when its name is the one
basedpython gives the class it synthesizes, so a plain tuple is not read as an instance of it.

```by
from typing import NamedTuple

def instances[T](cls: type[T]) -> list[T]:
    return []

xs = instances(NamedTuple("_AnonNamedTuple_deadbeef", [("a", int)]))
reveal_type(xs)  # revealed: list[_AnonNamedTuple_deadbeef]

# error: [invalid-argument-type]
xs.append((1,))
```
