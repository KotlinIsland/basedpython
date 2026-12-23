# default argument re-evaluation

in a `.by` file, the default value of a parameter is evaluated on each call:

```by
def append_one(items: list[int] = []):
    items.append(1)
    return items

append_one()  # [1]
append_one()  # [1]
```

in python, both calls would use the same list, and the second one would return `[1, 1]`

a name in a default is also read on each call:

```by
LIMIT = 2

def cap(n: int = LIMIT):
    return n

LIMIT = 3
cap()  # 3
```

a number, string, bool, `None` or `...` is the same on each call, so it stays an ordinary python
default

a default cannot use another parameter. `def g(a: int, b: int = a + 1)` is an
`unresolved-reference` error

## what `inspect.signature` shows

a default that is evaluated on each call has a marker in the signature. the `repr` of the marker
shows the default:

```by
import inspect

LIMIT = 2

def f(a: int, b: list[int] = [], c: int = LIMIT, d: int = 0):
    ...

print(inspect.signature(f))
# (a: int, b: list[int] = <default: []>, c: int = <default: LIMIT>, d: int = 0)
```

transpiles to:

```python
_MISSING: Any = _by_default("[]", __name__, "_MISSING")
_MISSING2: Any = _by_default("LIMIT", __name__, "_MISSING2")

def f(a: int, b: list[int] = _MISSING, c: int = _MISSING2, d: int = 0):
    if b is _MISSING:
        b = []
    if c is _MISSING2:
        c = LIMIT
    ...
```

- the marker is not the value. `parameters["c"].default == 2` is `False`
- the text can differ from the source. `= Red` for an enum member is shown as
    `<default: Color.Red>`, and comments and line breaks are removed
- passing a marker to its own parameter is the same as leaving out the argument. this also
    applies to the arguments from `BoundArguments.apply_defaults()`
- copying or pickling a marker gives the same marker
- a required parameter after one with a default is shown as `<required>`. passing that marker
    raises a `TypeError`
- a parameter without an annotation has no type at runtime, so a
    [protocol test](parametric-type-tests.md#a-default-evaluated-per-call-records-no-type)
    against the function raises an error

## class attributes

a value in a class body is evaluated once, as in python:

```by
class Fight:
    var last_contact: int = 0
    var seen: set[int] = set()
```

every `Fight` has the same `seen` set. the linter reports this as [`RUF012`](linter.md)

to have a set for each instance, assign it in `init`:

```by
class Fight:
    var seen: set[int]

    init():
        self.seen = set()
```
