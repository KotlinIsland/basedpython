# basedpython: literal arithmetic for float and complex

ty supports literal arithmetic on `int`s — `1 + 1` is inferred as `Literal[2]`. In basedpython
files, the same goes for `float` and `complex` literals, including mixed numeric operations

## float + float

```by
reveal_type(1.0 + 2.0)  # revealed: 3.0
reveal_type(5.5 - 2.25)  # revealed: 3.25
reveal_type(2.0 * 3.5)  # revealed: 7.0
reveal_type(10.0 / 4.0)  # revealed: 2.5
reveal_type(7.5 // 2.0)  # revealed: 3.0
reveal_type(7.5 % 2.0)  # revealed: 1.5
reveal_type(2.0 ** 3.0)  # revealed: 8.0
```

## float precision is preserved

ieee 754 semantics — `0.1 + 0.2` is exactly what python computes, not `0.3`

```by
reveal_type(0.1 + 0.2)  # revealed: 0.30000000000000004
```

## floor division and modulo

`//` and `%` give what python gives. `0.1` is a little more than a tenth, so `1.0 // 0.1` is `9.0`
even though `1.0 / 0.1` rounds to `10.0`, and `5.0 % 0.1` leaves almost a whole `0.1` over

```by
reveal_type(1.0 / 0.1)  # revealed: 10.0
reveal_type(1.0 // 0.1)  # revealed: 9.0
reveal_type(5.0 % 0.1)  # revealed: 0.09999999999999973
```

the quotient rounds toward negative infinity, and the remainder takes the sign of the divisor

```by
reveal_type(-7.5 // 2.0)  # revealed: -4.0
reveal_type(-7.5 % 2.0)  # revealed: 0.5
reveal_type(7.5 % -2.0)  # revealed: -0.5
reveal_type(-5.0 // float("inf"))  # revealed: -1.0
reveal_type(-5.0 % float("inf"))  # revealed: inf
```

## overflow

a sum or product too large for a float is infinite, as it is in python

```by
reveal_type(1e308 * 10)  # revealed: inf
reveal_type(-1e308 - 1e308)  # revealed: -inf
```

## int promoted to float

```by
reveal_type(1 + 2.0)  # revealed: 3.0
reveal_type(2.0 + 1)  # revealed: 3.0
reveal_type(10 / 4)  # revealed: 2.5
reveal_type(10.0 / 4)  # revealed: 2.5
reveal_type(7 // 2.5)  # revealed: 2.0
```

## int / int produces a float literal

`/` is true division; the result is exact when representable in `f64`

```by
reveal_type(2 / 2)  # revealed: 1.0
reveal_type(7 / 2)  # revealed: 3.5
reveal_type(1 / 3)  # revealed: 0.3333333333333333
reveal_type(0 / -5)  # revealed: -0.0
```

python rounds the exact quotient to the nearest float once, even when an operand is too large for a
float to hold exactly. `9007199254740993` is not a float, and converting it to one before dividing
would give `3002399751580330.5`

```by
reveal_type(9007199254740993 / 3)  # revealed: 3002399751580331.0
```

## int to a negative power produces a float literal

python computes an int raised to a negative int as a float power

```by
reveal_type(2 ** -1)  # revealed: 0.5
reveal_type((-2) ** -3)  # revealed: -0.125
```

`0 ** -1` raises `ZeroDivisionError`, so it is `Never` (the function is never called, so the example
runs)

```by
def _():
    reveal_type(0 ** -1)  # revealed: Never
```

## bool promoted through float

```by
reveal_type(True + 1.5)  # revealed: 2.5
reveal_type(2.5 + False)  # revealed: 2.5
```

## complex + complex

```by
reveal_type(1j + 2j)  # revealed: 3j
reveal_type(3j - 1j)  # revealed: 2j
reveal_type(2j * 3j)  # revealed: (-6+0j)
reveal_type(4j / 2j)  # revealed: (2+0j)
```

## mixed complex with int and float

```by
reveal_type(1 + 2j)  # revealed: (1+2j)
reveal_type(2j + 1)  # revealed: (1+2j)
reveal_type(1.5 + 2j)  # revealed: (1.5+2j)
reveal_type(2j + 1.5)  # revealed: (1.5+2j)
reveal_type((1 + 2j) * (3 + 4j))  # revealed: (-5+10j)
reveal_type((1 + 2j) - (1 + 1j))  # revealed: 1j
reveal_type((4 + 2j) / (1 + 1j))  # revealed: (3-1j)
reveal_type(1.0 - 0j)  # revealed: (1+0j)
```

## complex division divides by the larger part of the divisor

python divides both parts of the dividend and the divisor by whichever part of the divisor is larger
in magnitude, so a divisor whose parts square to less than the smallest float still divides

```by
reveal_type(1e200j / 1e-200j)  # revealed: (inf+0j)
```

## complex arithmetic with a real operand from python 3.14

```toml
[environment]
python-version = "3.14"
```

from python 3.14 an int or float operand is combined with each part of the complex directly, rather
than first being made a complex with a zero imaginary part, so the sign of a zero part can differ
from earlier versions

```by
reveal_type(1.0 - 0j)  # revealed: (1-0j)
reveal_type(2.0 / (1 + 0j))  # revealed: (2-0j)
reveal_type(1j * -0.0)  # revealed: (-0-0j)
```

## complex arithmetic whose result depends on the build

python's c source for complex multiplication and division lets the compiler fuse a multiplication
into the addition after it, which rounds once instead of twice. where that changes the result, it is
not folded

```by
reveal_type((-7.025221615255873e-05 - 6.990811632839563e-05j) * (-0.0009464700597065451 + 95921.90381919515j))  # revealed: int | float | complex
```

## complex floor-div, mod, and pow fall through to dunder dispatch

python forbids `//` and `%` on complex; pow on complex is not modelled as a literal here, so it
widens to the nominal `complex` instance via typeshed's `__pow__`

```by
# error: [unsupported-operator]
reveal_type(1j // 2j)  # revealed: Unknown
# error: [unsupported-operator]
reveal_type(1j % 2j)  # revealed: Unknown
reveal_type(2j ** 2)  # revealed: complex
```

## division by zero is `Never`

`1.0 / 0` raises `ZeroDivisionError` rather than producing `inf`, so it is `Never` (see
`basedpython_precise_raising_literal_operations.md`)

```by
# error: [division-by-zero]
reveal_type(1.0 / 0)  # revealed: Never
```

## a power that raises is `Never`

a power too large for a float raises `OverflowError`, rather than producing `inf` as a sum or a
product does, and zero to a negative power raises `ZeroDivisionError`

```by
def _():
    reveal_type(10.0 ** 400)  # revealed: Never
    reveal_type(0.0 ** -1.0)  # revealed: Never
```

a power too small for a float is zero, without raising

```by
reveal_type(10.0 ** -400)  # revealed: 0.0
```

## a negative float to a fractional power is a complex

`(-1.0) ** 0.5` is a complex at runtime, so it widens to the union that includes `complex`

```by
reveal_type((-1.0) ** 0.5)  # revealed: int | float | complex
```
