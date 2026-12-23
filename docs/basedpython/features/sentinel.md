# sentinel

the `sentinel` statement declares a named sentinel object:

```by
sentinel MISSING
```

transpiles to:

```python
MISSING = sentinel("MISSING")
```

this is the output for python 3.15 or later, where `sentinel` is a builtin. an older target uses
[a polyfill](#polyfill)

## using a sentinel

the name is also the type of the sentinel, so it can be used in an annotation. `is` narrows it:

```by
sentinel MISSING

def f(x: int | MISSING = MISSING) -> int:
    if x is MISSING:
        return 0
    return x  # `x` is an `int` here
```

`is` with a sentinel tests identity, as it does
[with `None`](differences-from-python.md#is-is-an-instance-check). `x is MISSING` is the same in
python, and `x is int | MISSING` transpiles to `isinstance(x, int) or x is MISSING`

a sentinel can be imported from another module and used in the same way. it is included in the
[generated `__all__`](export-imports.md) of its module

`sentinel` is a soft keyword, so it can still be used as a name, as in `sentinel = 5`

## in a class

a sentinel in a class body is named after the class too:

```by
class Config:
    sentinel UNSET
```

transpiles to:

```python
class Config:
    UNSET = sentinel("Config.UNSET")
```

pickle uses this name, so unpickling a sentinel gives back the same object. before python 3.15,
a sentinel in a nested `private` class cannot be pickled

## in a function

a sentinel declared in a function is a new object each time the function runs. its type is
`sentinel`, and its name cannot be used in an annotation or with `is` (`invalid-type-form`)

## polyfill

`sentinel` is a builtin from python 3.15 ([PEP 661](https://peps.python.org/pep-0661/)). for an
older target `typing_extensions.Sentinel` is used, so `typing_extensions` 4.14 or later has to be
installed where the program runs:

```python
from typing_extensions import Sentinel

MISSING = Sentinel("MISSING")
```

from `typing_extensions` 4.16 the sentinel behaves like the builtin: its `repr` is `MISSING`, and
pickling or copying it gives back the same object. in 4.14 and 4.15 its `repr` is `<MISSING>`, and
it cannot be pickled or copied
