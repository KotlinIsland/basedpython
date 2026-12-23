# The `basedpython_extensions` module

`basedpython_extensions` holds the typing features basedpython adds. It is the
`basedpython-extensions` distribution, written in basedpython, so a program that imports it needs
the distribution installed. ty reads the definitions the distribution writes as the ones it gives
these features itself, which it declares in a bundled core of its own for the types it infers where
nothing is imported.

## The distribution's names are the checker's own

The distribution below defines each name as it does at run time. Imported, each is the special form,
the class or the decorator ty knows:

```toml
[environment]
python = "/.venv"

[rules]
unused-return-value = "warn"
```

`/.venv/<path-to-site-packages>/basedpython_extensions/__init__.by`:

```by
def ignorable_return_value[T](declaration: T, /) -> T:
    return declaration

private class Marker:
    def __class_getitem__(cls, arguments: object) -> type[Marker]:
        return cls

UnsafeUnion = Marker
Repeating = Marker
Unknown = Marker

private class LiteralRangeForm:
    def __class_getitem__(cls, ends: object) -> object:
        return cls

LiteralRange = LiteralRangeForm

class Character(str):
    @property
    def character_count(self) -> 1:
        return 1
```

`main.py`:

```py
from basedpython_extensions import Character, LiteralRange, Repeating, Unknown, UnsafeUnion

def f(
    a: LiteralRange[0, 3],
    b: UnsafeUnion[int, str],
    c: Unknown,
    d: Character,
    e: tuple[int, Repeating[str]],
):
    reveal_type(a)  # revealed: LiteralRange[0, 3]
    reveal_type(b)  # revealed: UnsafeUnion[int, str]
    reveal_type(c)  # revealed: Unknown
    reveal_type(d)  # revealed: Character
    reveal_type(e)  # revealed: tuple[int, *tuple[str, ...]]
```

A name read through the module is the same:

```py
import basedpython_extensions

def g(a: basedpython_extensions.LiteralRange[0, 3]):
    reveal_type(a)  # revealed: LiteralRange[0, 3]
```

The distribution's `Character` is the class ty infers as the element of a `str`, so a grapheme read
off a string is one:

`graphemes.by`:

```by
from basedpython_extensions import Character

def h(s: str, c: Character, x: object):
    first: Character? = s.first  # ok
    reveal_type(c.character_count)  # revealed: 1
    if x is Character:
        reveal_type(x)  # revealed: Character
```

A subclass of it is a subclass of the class ty infers:

`letters.by`:

```by
from basedpython_extensions import Character

class Letter(Character): ...

def k(letter: Letter):
    c: Character = letter  # ok
    reveal_type(letter.first)  # revealed: Character
```

And its decorators are the return value markers:

`markers.py`:

```py
from basedpython_extensions import ignorable_return_value

@ignorable_return_value
def prime(key: str) -> bytes:
    return b""

def load(key: str) -> bytes:
    return b""

prime("k")  # ok
load("k")  # error: [unused-return-value]
```

## `@abstract` declares a class or a method abstract

```toml
[environment]
python = "/.venv"
python-version = "3.12"
```

`/.venv/<path-to-site-packages>/basedpython_extensions/__init__.by`:

```by
from abc import abstractmethod

def abstract[T: (...) -> object](declaration: T, /) -> T:
    if isinstance(declaration, type):
        return declaration
    return abstractmethod(declaration)
```

On a class it is the `abstract` keyword, so the class can't be constructed though it has no abstract
method:

`classes.py`:

```py
from basedpython_extensions import abstract

@abstract
class Shape:
    name: str = "shape"

class Square(Shape): ...

# error: [abstract-class-instantiation] "Cannot instantiate abstract class `Shape`"
Shape()
Square()  # ok
reveal_type(Shape)  # revealed: <class 'Shape'>
```

On a method it is `abc.abstractmethod`:

`methods.py`:

```py
from abc import abstractmethod
from basedpython_extensions import abstract

class Shape:
    @abstract
    def area(self) -> float: ...  # ok: an abstract method needs no body
    @property
    @abstract
    def name(self) -> str: ...
    @classmethod
    @abstract
    def make(cls) -> "Shape": ...

class Named(Shape):
    @property
    def name(self) -> str:
        return "named"

class Square(Named):
    def area(self) -> float:
        return 1.0

    @classmethod
    def make(cls) -> "Square":
        return cls()

# error: [abstract-class-instantiation] "Cannot instantiate `Shape` with unimplemented abstract methods `area`, `name` and `make`"
Shape()
# error: [abstract-class-instantiation] "Cannot instantiate `Named` with unimplemented abstract methods `area` and `make`"
Named()
Square()  # ok
# error: [abstract-method-call]
Shape.make()
```

Python looks such a method up in the first class of the MRO that defines it, so a class mixed in
later doesn't implement it, as it does an `abstract def`:

`mixed_in.by`:

```by
from basedpython_extensions import abstract

@abstract
class D:
    @abstract
    def greet(self) -> str

class Impl:
    def greet(self) -> str:
        return "hi"

class E(D, Impl)

# error: [abstract-class-instantiation] "Cannot instantiate `E` with unimplemented abstract method `greet`"
E()
```

A function of the project's own with that name is an ordinary decorator:

`own.py`:

```py
def abstract[T](declaration: T) -> T:
    return declaration

@abstract
class Shape: ...

Shape()  # ok
```

## The distribution's `CallSite` and `Yield` are the checker's own

The distribution's `CallSite` is the class of the site a call is filled with, and its `Yield` the
member of a `raises` clause:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/basedpython_extensions/__init__.by`:

```by
final class CallSite:
    @classmethod
    def here(cls) -> CallSite:
        return cls()

class Yield[in Suppresses: BaseException = Never, out MaySuppress: BaseException = Suppresses]: ...
```

`sites.by`:

```by
from collections.abc import Generator
from basedpython_extensions import CallSite as Site, Yield

def state(initial: int, context site: Site) -> Site:
    return site

let count = state(0)  # ok: the call is filled with its site
reveal_type(count.start_line)  # revealed: int

def ignore_type_errors() -> Generator[None] raises Yield[Suppresses=TypeError]:
    try:
        yield
    except TypeError:
        pass
```

A python module makes a site for the place it asks from:

`callers.py`:

```py
from basedpython_extensions import CallSite

reveal_type(CallSite.here())  # revealed: CallSite
```

## `@builtin_function` declares a function written in C

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/basedpython_extensions/__init__.by`:

```by
def builtin_function[T](declaration: T, /) -> T:
    return declaration
```

The stub of an extension module marks the functions that python makes no method of:

`extension.pyi`:

```pyi
from typing import Never
from basedpython_extensions import builtin_function

@builtin_function
def measure(value: object) -> int: ...
@builtin_function
def stop() -> Never: ...
```

`uses_extension.py`:

```py
from extension import measure, stop

class Ruler:
    measure = measure

reveal_type(Ruler().measure("a"))  # revealed: int

def f(flag: bool) -> int:  # ok: `stop` never returns
    if flag:
        return 1
    stop()
```

## Without the distribution, the import is unresolved

Nothing bundled answers to the name, since an import of it fails where the distribution is not
installed:

```py
# error: [import-not-found] "Cannot resolve imported module `basedpython_extensions`"
from basedpython_extensions import LiteralRange
```

## `ty_extensions` holds only ty's own names

The names basedpython adds are not in `ty_extensions`:

```py
from ty_extensions import Intersection  # ok

# error: [missing-module-member] "Module `ty_extensions` has no member `UnsafeUnion`"
from ty_extensions import UnsafeUnion

# error: [missing-module-member] "Module `ty_extensions` has no member `LiteralRange`"
from ty_extensions import LiteralRange

# error: [missing-module-member] "Module `ty_extensions` has no member `Repeating`"
from ty_extensions import Repeating

# error: [missing-module-member] "Module `ty_extensions` has no member `Character`"
from ty_extensions import Character

# error: [missing-module-member] "Module `ty_extensions` has no member `ignorable_return_value`"
from ty_extensions import ignorable_return_value

# error: [missing-module-member] "Module `ty_extensions` has no member `required_init`"
from ty_extensions import required_init

# error: [missing-module-member] "Module `ty_extensions` has no member `builtin_function`"
from ty_extensions import builtin_function

# error: [missing-module-member] "Module `ty_extensions` has no member `CallSite`"
from ty_extensions import CallSite

# error: [missing-module-member] "Module `ty_extensions` has no member `Yield`"
from ty_extensions import Yield

# error: [missing-module-member] "Module `ty_extensions` has no member `TypeInfo`"
from ty_extensions import TypeInfo
```
