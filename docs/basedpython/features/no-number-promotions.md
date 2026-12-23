# float and complex without promotion

in a `.by` file, `float` does not include `int`, and `complex` does not include `int` or
`float`:

```by
def takes(x: float) -> None: ...

takes(1.0)
takes(1)  # error: [invalid-argument-type]
```

in python, the type annotation `float` [means][spec] `int | float`, and `complex` means
`int | float | complex`. to accept both in basedpython, write `int | float`

## where it applies

it applies to every type in a `.by` file, including the parts of another type:

```by
a: A & float
b: float | None
c: not float
d: (float) -> int
```

`float` and `complex` in other expressions are the ordinary classes, as in `float("1")`

in transpiled output, `float` in an annotation is written as `JustFloat`, and `complex` as
`JustComplex`. these are names for the same classes

## the standard library

the standard library functions that accept an `int` are typed as `int | float`. those that
return a `float` are typed as `float`:

```by
import math
import time

time.sleep(1)
reveal_type(math.pi)  # float
```

## python files

a `.py` file keeps the python meaning, and a `.by` file that imports it sees `int | float`

to use the basedpython meaning in `.py` files:

```toml
[tool.basedpython.analysis]
strict-float = true
```

it applies to both `float` and `complex`:

```python
def scale(x: float) -> float:
    return x * 2.0

scale(1.5)
scale(1)  # error: [invalid-argument-type]
```

to use it for some files, set it in an
[override](../configuration.md#per-path-overrides)

[`by compile`](../cli-reference.md#by-compile) also reads this option. a value that is always a
`float` is stored without an object, which makes the compiled code faster

## inlay hints

in a `.py` file, an inlay hint shows the types that are added:

```python
def f(x: float⟨ | int⟩, y: complex⟨ | float | int⟩): ...
```

[spec]: https://typing.readthedocs.io/en/latest/spec/special-types.html#special-cases-for-float-and-complex
