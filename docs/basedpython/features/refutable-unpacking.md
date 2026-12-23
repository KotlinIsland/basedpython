# refutable unpacking

the `refutable-unpacking` rule reports an unpacking that may fail, because the type of the value
does not say how many elements it has:

```python
def f() -> tuple[int, ...]:
    return ()

a, b = f()  # error: `tuple[int, ...]` may not have exactly 2 elements
```

at runtime this raises `ValueError`. when the type has a length, it is checked against the targets,
and a mismatch is an ordinary assignment error:

```python
def f() -> tuple[int, str]:
    return (1, "a")

a, b = f()  # ok
```

the rule applies to `.py` and `.by` files. it covers every iterable, such as a `list`, a `set`, a
generator, or a class with an `__iter__`:

```python
def f(numbers: list[int]):
    a, b = numbers  # error: `list[int]` may not have exactly 2 elements
```

and every place that unpacks: assignments, `for` loops, `with` statements and comprehensions:

```python
def f(rows: list[list[int]]):
    for a, b in rows:  # error: `list[int]` may not have exactly 2 elements
        ...
```

## starred targets

a starred target accepts any number of elements, so only the other targets are required:

```python
def f(numbers: list[int]):
    first, *rest = numbers  # error: `list[int]` may not have at least 1 element
    (*everything,) = numbers  # ok
```

a [mixed tuple](tuple-types.md) has a known start and end:

```python
def f(values: tuple[int, *tuple[str, ...], bool]):
    first, *middle, last = values  # ok
```

## unpacked arguments

`f(*values)` is checked against the positional parameters of `f`. a mismatch would raise
`TypeError`:

```python
def f(a: int, b: int, c: int = 0): ...

def g(values: tuple[int, ...]):
    f(*values)  # error: `tuple[int, ...]` may not have between 2 and 3 elements
    f(1, *values)  # error: `tuple[int, ...]` may not have between 1 and 2 elements
```

an `*args` parameter accepts any number of elements, so only the parameters before it are required:

```python
def takes_any(*args: int): ...
def takes_one_then_any(a: int, *args: int): ...

def f(values: tuple[int, ...]):
    takes_any(*values)  # ok
    takes_one_then_any(*values)  # error: `tuple[int, ...]` may not have at least 1 element
    takes_one_then_any(1, *values)  # ok
```

passing on the arguments of a `ParamSpec` is not reported:

```python
from collections.abc import Callable

def deco[**P, R](func: Callable[P, R]) -> Callable[P, R]:
    def wrapper(*args: P.args, **kwargs: P.kwargs) -> R:
        return func(*args, **kwargs)  # ok

    return wrapper
```

## checking the length first

a check of the length narrows a tuple:

```python
def f(values: tuple[int, ...]):
    if len(values) == 2:
        a, b = values  # ok
```

a truthiness check shows that a tuple has at least one element. neither check works for a `list`:

```python
def f(parts: tuple[str, ...], names: list[str]):
    if parts:
        *parent, leaf = parts  # ok
        a, b = parts  # error: may not have exactly 2 elements
    if names:
        *rest, last = names  # error: may not have at least 1 element
```

a subclass of `tuple` that defines `__bool__` is not narrowed by a truthiness check

## values without a type

these are not reported:

- a value of type `Any`
- a value whose elements have no type, such as an `*args` parameter without an annotation or a plain
    `tuple`
- a parameter without an annotation, whose type is [inferred from how it is used](sound-types.md)

these are:

- a `list[Any]`, because its length is unknown
- a value whose type is a type variable with a bound of unknown length

```python
from typing import Any

def f(value: Any, key, *args):
    a, b = value  # ok
    row, col = key  # ok
    x, y = args  # ok

def g[T: tuple[int, ...]](values: T):
    a, b = values  # error: `T` may not have exactly 2 elements
```

## configuration

the rule is on by default. to turn it off:

```toml
[tool.basedpython.rules]
refutable-unpacking = "ignore"
```

or, for one line, `# ty: ignore[refutable-unpacking]`
