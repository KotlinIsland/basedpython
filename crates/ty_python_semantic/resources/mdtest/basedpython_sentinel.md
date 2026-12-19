# basedpython: sentinel declarations

`sentinel NAME` declares a sentinel and binds `NAME` to it. it lowers to `NAME = sentinel("NAME")`,
the builtin of [PEP 661](https://peps.python.org/pep-0661/), on python 3.15 and later, and to
`NAME = Sentinel("NAME")` from `typing_extensions` before it, and ty reads it as it reads either of
those

```toml
[environment]
python-version = "3.12"
```

## the declared name

the name holds the sentinel, whose type is the sentinel itself

```by
sentinel MISSING

reveal_type(MISSING)  # revealed: MISSING
```

## multiple in same module

each declaration makes a sentinel of its own

```by
sentinel MISSING
sentinel UNSET

def takes_missing(x: MISSING) -> None: ...

takes_missing(MISSING)
takes_missing(UNSET)  # error: [invalid-argument-type]
```

## a default and a union annotation

```by
sentinel MISSING

def f(x: int | MISSING = MISSING) -> int:
    reveal_type(x)  # revealed: int | MISSING
    return 0

f()
f(1)
f(MISSING)
```

## narrowing with `is`

`is` tests whether the value has the type the sentinel names, which only the sentinel has, so it
narrows both ways

```by
sentinel MISSING

def f(x: int | MISSING = MISSING) -> int:
    if x is MISSING:
        reveal_type(x)  # revealed: MISSING
        return 0
    reveal_type(x)  # revealed: int
    return x

def g(x: str | MISSING) -> str:
    if x is not MISSING:
        reveal_type(x)  # revealed: str
        return x
    reveal_type(x)  # revealed: MISSING
    return ""
```

## imported from another module

`consts.by`:

```by
sentinel MISSING
```

`main.by`:

```by
import consts
from consts import MISSING

reveal_type(MISSING)  # revealed: MISSING
reveal_type(consts.MISSING)  # revealed: MISSING

def f(x: int | MISSING = MISSING) -> int:
    if x is MISSING:
        return 0
    reveal_type(x)  # revealed: int
    return x

def g(x: int | consts.MISSING = consts.MISSING) -> int:
    if x is consts.MISSING:
        return 0
    reveal_type(x)  # revealed: int
    return x
```

## declared in a stub

`lib.byi`:

```byi
sentinel MISSING
```

`main.by`:

```by
from lib import MISSING

reveal_type(MISSING)  # revealed: MISSING

def f(x: int | MISSING) -> int:
    if x is MISSING:
        return 0
    return x
```

## in a class body

a sentinel declared in a class body is named by the classes it stands in, the name pickle finds it
by: `sentinel MISSING` in `C` lowers to `MISSING = sentinel("C.MISSING")`, and one in a class nested
in `C` to `sentinel("C.Inner.UNSET")`, which `mismatched-sentinel-name` expects of those definitions
written out

```by
class C:
    sentinel MISSING

    class Inner:
        sentinel UNSET

reveal_type(C.MISSING)  # revealed: MISSING
reveal_type(C.Inner.UNSET)  # revealed: UNSET

def f(x: int | C.MISSING) -> int:
    if x is C.MISSING:
        return 0
    reveal_type(x)  # revealed: int
    return x
```

## in a function

a function makes another sentinel each time it runs, so the name holds an instance of the class
rather than a sentinel of its own, and names no type

```by
def f(x: object) -> bool:
    sentinel LOCAL
    reveal_type(LOCAL)  # revealed: sentinel
    # error: [invalid-type-form]
    return x is LOCAL
```

## not a name reference

the `sentinel` keyword is not a name lookup — there is no spurious "undefined name" diagnostic

```by
sentinel A
```
