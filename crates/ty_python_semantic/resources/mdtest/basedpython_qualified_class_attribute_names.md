# Qualified class attribute names

pickle finds a class attribute by its path from the module, so under
`qualified-class-attribute-names` a functional typing definition in a class body is expected to be
named by the classes it stands in, followed by its own name, which is how python's `__qualname__`
spells it. it decides what the `mismatched-*-name` rules expect

## Names in class bodies

```toml
[analysis]
qualified-class-attribute-names = true

[environment]
python-version = "3.12"
```

```py
from enum import Enum
from typing import NewType, ParamSpec, TypeAliasType, TypedDict, TypeVar, TypeVarTuple

class C:
    Id = NewType("C.Id", int)  # ok
    T = TypeVar("C.T")  # ok
    P = ParamSpec("C.P")  # ok
    Ts = TypeVarTuple("C.Ts")  # ok
    Number = TypeAliasType("C.Number", int)  # ok
    Movie = TypedDict("C.Movie", {"title": str})  # ok
    Color = Enum("C.Color", "RED")  # ok
```

the variable's name alone is reported, and the fix writes the qualified name. ty marks the fix as
unsafe, since changing the name changes what pickle looks the object up by:

```py
class D:
    Id = NewType("Id", int)  # snapshot: mismatched-newtype-name
```

```snapshot
warning[mismatched-newtype-name]: The name passed to `NewType` must match the variable it is assigned to, qualified by its enclosing classes
  --> src/mdtest_snippet.py:13:18
   |
13 |     Id = NewType("Id", int)  # snapshot: mismatched-newtype-name
   |                  ^^^^ Expected "D.Id", got "Id"
help: Use `"D.Id"` as the name
   |
12 | class D:
   -     Id = NewType("Id", int)  # snapshot: mismatched-newtype-name
13 +     Id = NewType("D.Id", int)  # snapshot: mismatched-newtype-name
14 | class Outer:
   |
note: This is an unsafe fix and may change runtime behavior
```

a nested class adds its name to the path, and the type parameters of a generic class add nothing:

```py
class Outer:
    class Inner:
        Id = NewType("Outer.Inner.Id", int)  # ok
        # error: [mismatched-typevar-name] "Expected "Outer.Inner.T", got "Inner.T""
        T = TypeVar("Inner.T")

class Box[T]:
    Id = NewType("Box.Id", int)  # ok
```

a name a class body declares `global` or `nonlocal` binds in the module or a function, so it is
expected unqualified:

```py
Global = None

class E:
    global Global
    Global = NewType("Global", int)  # ok

def g():
    Local = None

    class F:
        nonlocal Local
        Local = NewType("Local", int)  # ok
```

a `NewType` takes the qualified name for its `__qualname__` and the part after the last dot for its
`__name__`, which is the name ty shows it by:

```py
reveal_type(C.Id)  # revealed: <NewType pseudo-class 'Id'>
reveal_type(C.Id(1))  # revealed: Id
```

## Names in functions

pickle finds nothing among a function's locals, so a function starts the path over: a definition in
a function is expected to be named by its own name, and one in a class the function defines by that
class's path

```toml
[analysis]
qualified-class-attribute-names = true
```

```py
from typing import NewType, TypeVar

def f():
    Id = NewType("Id", int)  # ok

    class C:
        Id = NewType("C.Id", int)  # ok
        # error: [mismatched-typevar-name] "Expected "C.T", got "f.C.T""
        T = TypeVar("f.C.T")

class Service:
    def method(self):
        Id = NewType("Id", int)  # ok
```

## Names in stubs

a class attribute in a stub is expected to be named by its class path too, as the runtime it
describes names it. changing the name has no effect on pickling there, so the fix is safe

```toml
[analysis]
qualified-class-attribute-names = true
```

`models.pyi`:

```pyi
from typing import NewType

class C:
    Id = NewType("Id", int)  # snapshot: mismatched-newtype-name
```

```snapshot
warning[mismatched-newtype-name]: The name passed to `NewType` must match the variable it is assigned to, qualified by its enclosing classes
 --> src/models.pyi:4:18
  |
4 |     Id = NewType("Id", int)  # snapshot: mismatched-newtype-name
  |                  ^^^^ Expected "C.Id", got "Id"
help: Use `"C.Id"` as the name
  |
3 | class C:
  -     Id = NewType("Id", int)  # snapshot: mismatched-newtype-name
4 +     Id = NewType("C.Id", int)  # snapshot: mismatched-newtype-name
  |
```

## Enums given a `qualname`

a `qualname` argument gives pickle the qualified name itself, so the enum keeps the variable's name
alone

```toml
[analysis]
qualified-class-attribute-names = true
```

```py
from enum import Enum

class C:
    Shade = Enum("Shade", "DARK", qualname="C.Shade")  # ok
    # error: [mismatched-enum-name] "Expected "C.Tone", got "Tone""
    Tone = Enum("Tone", "WARM")
    # error: [mismatched-enum-name] "Expected "Hue", got "C.Hue""
    Hue = Enum("C.Hue", "RED", qualname="C.Hue")
```

## Named tuples keep the variable's name

a `typename` must be an identifier, so a named tuple in a class body is expected to be named by the
variable alone

```toml
[analysis]
qualified-class-attribute-names = true
```

```py
from collections import namedtuple
from typing import NamedTuple

class C:
    Point = NamedTuple("Point", [("x", int)])  # ok
    Pair = namedtuple("Pair", "x y")  # ok
```

## Sentinels

```toml
[analysis]
qualified-class-attribute-names = true

[environment]
python-version = "3.15"
```

```py
class C:
    MARKER = sentinel("C.MARKER")  # ok
    UNQUALIFIED = sentinel("UNQUALIFIED")  # snapshot: mismatched-sentinel-name

    class Nested:
        MARKER = sentinel("C.Nested.MARKER")  # ok
        # error: [mismatched-sentinel-name] "Expected "C.Nested.PARTIAL", got "Nested.PARTIAL""
        PARTIAL = sentinel("Nested.PARTIAL")
```

```snapshot
info[mismatched-sentinel-name]: The name passed to `sentinel` does not match the variable it is assigned to, qualified by its enclosing classes
 --> src/mdtest_snippet.py:3:28
  |
3 |     UNQUALIFIED = sentinel("UNQUALIFIED")  # snapshot: mismatched-sentinel-name
  |                            ^^^^^^^^^^^^^ Expected "C.UNQUALIFIED", got "UNQUALIFIED"
help: Use `"C.UNQUALIFIED"` as the name
  |
2 |     MARKER = sentinel("C.MARKER")  # ok
  -     UNQUALIFIED = sentinel("UNQUALIFIED")  # snapshot: mismatched-sentinel-name
3 +     UNQUALIFIED = sentinel("C.UNQUALIFIED")  # snapshot: mismatched-sentinel-name
4 |
  |
note: This is an unsafe fix and may change runtime behavior
```

## With the option off

the definition is expected to be named by the variable alone, with ty's wording:

```toml
[analysis]
qualified-class-attribute-names = false

[environment]
python-version = "3.15"
```

```py
from typing import NewType, TypeVar

class C:
    Id = NewType("Id", int)  # ok
    T = TypeVar("T")  # ok
    Qualified = NewType("C.Qualified", int)  # snapshot: mismatched-newtype-name
```

```snapshot
warning[mismatched-newtype-name]: The name passed to `NewType` must match the variable it is assigned to
 --> src/mdtest_snippet.py:6:25
  |
6 |     Qualified = NewType("C.Qualified", int)  # snapshot: mismatched-newtype-name
  |                         ^^^^^^^^^^^^^ Expected "Qualified", got "C.Qualified"
help: Use `"Qualified"` as the name
  |
5 |     T = TypeVar("T")  # ok
  -     Qualified = NewType("C.Qualified", int)  # snapshot: mismatched-newtype-name
6 +     Qualified = NewType("Qualified", int)  # snapshot: mismatched-newtype-name
7 | class D:
  |
note: This is an unsafe fix and may change runtime behavior
```

a sentinel may be named by the variable alone or qualified by all of its classes:

```py
class D:
    MARKER = sentinel("MARKER")  # ok
    QUALIFIED = sentinel("D.QUALIFIED")  # ok

    class Nested:
        # error: [mismatched-sentinel-name] "Expected "D.Nested.PARTIAL", got "Nested.PARTIAL""
        PARTIAL = sentinel("Nested.PARTIAL")
```

## Under the `ty-compatible` preset

the preset leaves the option off, as ty expects a definition to be named by the variable alone

```toml
type-checking-preset = "ty-compatible"
```

```py
from typing import NewType

class C:
    Id = NewType("Id", int)  # ok
    # error: [mismatched-newtype-name] "Expected "Qualified", got "C.Qualified""
    Qualified = NewType("C.Qualified", int)
```

## In a `.by` file

a `.by` file expects the qualified name whatever the option says, as that is the name its lowering
writes

```toml
[analysis]
qualified-class-attribute-names = false
```

```by
from typing import NewType

class C:
    Id = NewType("C.Id", int)  # ok
    # error: [mismatched-newtype-name] "Expected "C.Plain", got "Plain""
    Plain = NewType("Plain", int)
```
