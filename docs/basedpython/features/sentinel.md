# sentinel

basedpython adds a `sentinel` statement for declaring named sentinel objects:

```by
sentinel MISSING
```

transpiles to:

```python
MISSING = sentinel("MISSING")
```

for a target of python 3.15 or later, where `sentinel` is a builtin. an older
target gets [a polyfill](#polyfill)

## using a sentinel

the name is both the sentinel and the type only it has, so it can stand in an
annotation, and `is` narrows it:

```by
sentinel MISSING

def f(x: int | MISSING = MISSING) -> int:
    if x is MISSING:
        return 0
    return x  # `x` is `int` here
```

`is` with a sentinel tests identity, as [with `None`](differences-from-python.md#is-is-an-instance-check),
since the only value of its type is the sentinel itself. it is written
`x is MISSING` in python, and `x is int | MISSING` as
`isinstance(x, int) or x is MISSING`

a sentinel imported from another module is used the same way, and a module's
[generated `__all__`](export-imports.md) lists its sentinels

## syntax

`sentinel NAME` declares a sentinel. the form is a soft keyword followed by a
single identifier and a newline. the identifier becomes the sentinel name (used
both as the python variable and as the string passed to `sentinel(...)`)

```by
sentinel MISSING
sentinel UNSET
```

in a class body the string is qualified by the classes the sentinel stands in, which is the name
pickle finds it by, so a pickled sentinel reads back as itself:

```by
class Config:
    sentinel UNSET
```

transpiles to:

```python
class Config:
    UNSET = sentinel("Config.UNSET")
```

python mangles the name of a `private` class in a class body, and pickle finds a mangled name
from python 3.15 on, so before 3.15 a sentinel in a nested `private` class does not pickle

a sentinel declared at module level or in a class body is a type of its own. one
declared in a function is a new sentinel each time the function runs, so there
the name is only known to hold an instance of `sentinel`, and names no type to
annotate with or to test against with `is`

## scope

`sentinel` is a soft keyword: in any other position (`sentinel = 5`,
`sentinel(...)`) it parses as a regular identifier

## polyfill

python 3.15 ships [PEP 661](https://peps.python.org/pep-0661/)'s builtin
`sentinel`. for a target before 3.15, `typing_extensions.Sentinel` is used
instead, so `typing_extensions` 4.14 or later has to be installed where the
program runs:

```python
from typing_extensions import Sentinel

MISSING = Sentinel("MISSING")
```

from `typing_extensions` 4.16 the polyfill reprs as `MISSING`, as the builtin
does, and pickling or copying it gives back the same object. 4.14 and 4.15
repr it as `<MISSING>` and cannot pickle or copy it
