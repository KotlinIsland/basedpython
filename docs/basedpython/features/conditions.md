# boolean conditions

these rules report a condition that treats two different values alike, or that is always true or
always false:

| rule                            | default | reports                                                                |
| ------------------------------- | ------- | ---------------------------------------------------------------------- |
| `truthiness-test-of-none-union` | warn    | `None` and another falsy value treated alike                           |
| `overlapping-condition`         | warn    | another sentinel, such as `False`, and an ordinary value treated alike |
| `redundant-condition`           | warn    | a condition whose result is fixed by its type                          |
| `redundant-condition-strict`    | off     | the same, in cases that are often intended                             |
| `redundant-boolean-comparison`  | warn    | a `bool` compared with `True` or `False`                               |

## `None` and another falsy value

`truthiness-test-of-none-union` reports a condition on an optional value that can also be falsy
without being `None`:

```python
def f(name: str | None):
    if not name:      # warning: `""` and `None` are both falsy
        ...
    if name is None:  # ok
        ...
```

an instance of a class with no `__bool__` or `__len__` counts as truthy here, so `if not a` on an
optional instance is not reported

## overlapping conditions

`overlapping-condition` reports the same thing for other sentinels. it looks at the values that
satisfy the condition, and reports when one member of the union always does and another only
sometimes does:

```python
from typing import Literal

def f(result: list[int] | Literal[False]):
    if result:           # ok
        ...
    if not result:       # warning: does not distinguish between `False` and `[]`
        ...
    if result is False:  # ok
        ...
```

`if a` looks at the truthy values, and `if not a` at the falsy ones

each operand of `and` and `or` is a condition of its own:

```by
def f(a: list[int] | False, name: str | False):
    if not a or not name:  # two warnings, one per operand
        ...
```

an instance of a class whose `__bool__` always returns `True` is never falsy, so neither test is
reported:

```by
class A:
    def __bool__(self) -> True:
        return True

def f(a: A | False):
    if a:      # ok
        ...
    if not a:  # ok
        ...
```

without `__bool__` or `__len__`, a subclass of `A` could be falsy, so `if not a` is reported. to treat
such instances as always truthy, set `analysis.overlapping-condition-assume-truthy-instances`:

```toml
[analysis]
overlapping-condition-assume-truthy-instances = true
```

two members that each only sometimes satisfy the condition are not reported:

```by
def f(a: str | bytes, b: str | False):
    if a: ...      # ok
    if not b: ...  # warning: `False` is always falsy, a `str` only sometimes
```

members of the same class are not reported, such as `Literal[1] | Literal[2]` or `list[A] | list[B]`,
and neither are a class and its subclass

to stop reporting some classes, list them in `analysis.overlapping-condition-exempt-types`:

```toml
[analysis]
overlapping-condition-exempt-types = ["str"]
```

an entry is a qualified class name, such as `decimal.Decimal`, or the bare name of a builtin. an entry
that is not a valid class name is a configuration error, and one naming a class that does not exist
has no effect

## redundant conditions

`redundant-condition` reports a condition whose result is fixed by the type it tests.
`redundant-condition-strict`, off by default, reports the cases that are often intended, such
as a value that is itself `True` or `False`:

```python
def f(point: tuple[int]):
    if point:  # warning: a 1-element tuple is always truthy
        ...
```

`TYPE_CHECKING`, `sys.version_info`, `sys.platform`, `os.name` and values defined from them are not
reported:

```py
import sys
from typing import TYPE_CHECKING

if TYPE_CHECKING:                    # ok
    from collections.abc import Sequence

if sys.version_info >= (3, 12):      # ok
    ...
```

## redundant boolean comparisons

`redundant-boolean-comparison` reports a `bool` compared with `True` or `False`:

```python
def f(a: bool):
    if a == True:   # warning: write `a`
        ...
    if a is False:  # warning: write `not a`
        ...
    if a:           # ok
        ...
```

an operand of another type is not reported, such as a `bool?` or an `int`, and neither is a chained
comparison such as `a == True == b`
