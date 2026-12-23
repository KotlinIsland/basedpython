# string formatting

the format spec in an f-string is checked against the type of the value, and so is whether the
value has a useful text representation:

```python
class Point:
    def __init__(self, x: int):
        self.x = x

f"{Point(1)}"      # warning: prints `<__main__.Point object at 0x...>`
f"{Point(1):>10}"  # error: `Point` does not support a format spec
f"{'name':d}"      # error: `d` cannot format a `str`
```

these checks apply in `.py` and `.by` files

## format specs

an invalid spec is reported as `invalid-format-spec`

`str`, `int`, `float` and `complex` support the [format specification mini-language]. each accepts
a different part of it:

```python
f"{'name':,}"  # error: a `str` has no grouping
f"{1:.2}"      # error: an `int` has no precision
f"{1:.2f}"     # ok, `f` formats the `int` as a float
f"{1.0:x}"     # error: a `float` cannot be written in hexadecimal
f"{1:_x}"      # ok
```

`date`, `time` and `datetime` use the directives of `strftime`:

```python
from datetime import datetime

d = datetime(2001, 2, 3)

f"{d:%Y-%m-%d}"  # ok
f"{d:>10}"       # ok, but this is literal text and not an alignment
f"{d:%-d}"       # ok, although it does not work on every platform
f"{d:%Q}"        # error: there is no `%Q` directive
f"{d:%Y%}"       # error: a `%` without a directive
```

a class without a `__format__` method does not accept a spec, because python raises a `TypeError` for
it. this includes `list`, `bytes` and `None`

a class can define `__format__` with the specs that it accepts:

```python
from typing import Literal, override

class Temperature:
    @override
    def __format__(self, spec: Literal["", "c", "f"], /) -> str: ...

f"{Temperature():c}"  # ok
f"{Temperature():k}"  # error: [invalid-format-spec]
```

a conversion (`!s`, `!r` or `!a`) makes a `str`, so the spec has to be valid for a `str`:

```python
f"{[1]!r:>10}"  # ok
f"{[1]!r:d}"    # error
```

a spec that is not known until runtime is not checked, as in `f"{1.5:{width}.2f}"`

## values without a text representation

a class without a `__repr__` prints as its name and memory address. using such a value as text is
reported (`implicit-object-repr`), in an f-string or in a call of `str`, `repr`, `ascii`, `format`
or `print`:

```python
class Point: ...

print(Point())  # warning: [implicit-object-repr]
```

the method that is needed depends on how the value is used. any of the listed methods is enough:

| use                                           | methods                             |
| --------------------------------------------- | ----------------------------------- |
| `repr(x)`, `ascii(x)`, `f"{x!r}"`, `f"{x!a}"` | `__repr__`                          |
| `str(x)`, `print(x)`, `f"{x!s}"`              | `__str__`, `__repr__`               |
| `format(x)`, `f"{x}"`                         | `__format__`, `__str__`, `__repr__` |

so a class with only a `__str__` can be printed, but `repr` of it is reported

the `__repr__` that `@dataclass` generates counts, unless it is turned off with `repr=False`

### classes from the standard library and from stubs

a stub often leaves out `__repr__`, so a class that comes from a stub, or that inherits from one, is
not reported. the exception is a list of classes that are known to print an address, most of them in
the standard library:

```python
import threading

def helper(): ...

print(helper)                 # warning: prints `<function helper at 0x...>`
print(zip([1], [2]))          # warning: prints `<zip object at 0x...>`
print((y for y in []))        # warning: prints `<generator object at 0x...>`
print(threading.Event())      # warning: prints `<threading.Event object at 0x...>`
print(threading.Thread())     # ok, prints `<Thread(Thread-1, initial)>`
```

two options change which classes are reported:

```toml
[tool.basedpython.analysis]
# classes to report. this replaces the default list
implicit-object-repr-report-types = ["mylib.Handle"]
# classes to never report, along with their subclasses
implicit-object-repr-exempt-types = ["builtins.property"]
```

each entry is a qualified class name. a class in `builtins` can be written without the module, as in
`type`

## in the editor

- the parts of a format spec are highlighted separately

- completions in a spec offer what is valid there for the type of the value

- hovering a spec explains each part, and shows an example. for `f"{value:>12,.2f}"` where `value` is
    `1234.5678`:

    ```text
    1234.5678 formats as `    1,234.57`
    ```

[format specification mini-language]: https://docs.python.org/3/library/string.html#format-specification-mini-language
