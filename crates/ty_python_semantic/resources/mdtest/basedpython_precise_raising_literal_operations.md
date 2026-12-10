# basedpython: precise raising literal operations

an operation on literal operands that raises at runtime never produces a value, so `Never` is the
precise answer for it. its ordinary type is the type it would produce were it to return: `1 / 0` is
`float`, though it only ever raises `ZeroDivisionError`

`analysis.precise-raising-literal-operations` controls this in a python file. it is on under the
`strict` preset and off under `ty-compatible`. a `.by` file infers `Never` whatever it says

## raising operations are `Never`

```toml
[analysis]
precise-raising-literal-operations = true
float-literal-types = true
```

### division by zero

`/`, `//` and `%` by zero raise `ZeroDivisionError`. the `division-by-zero` diagnostic reports an
int or a bool divisor as before

```py
# error: [division-by-zero]
reveal_type(1 / 0)  # revealed: Never
# error: [division-by-zero]
reveal_type(1 // 0)  # revealed: Never
# error: [division-by-zero]
reveal_type(1 % False)  # revealed: Never
# error: [division-by-zero]
reveal_type(1.5 / 0)  # revealed: Never
reveal_type(1.5 // 0.0)  # revealed: Never
reveal_type(1.5 % -0.0)  # revealed: Never
reveal_type(5 % 0.0)  # revealed: Never
```

an augmented assignment folds as the operation it stands for

```py
x = 1
# error: [division-by-zero]
x /= 0
reveal_type(x)  # revealed: Never
```

### zero to a negative power

```py
reveal_type(0**-1)  # revealed: Never
reveal_type(0.0**-0.5)  # revealed: Never
```

### a float power that overflows

a float power too large for a float raises `OverflowError`. an int power has no such limit, and one
too small for a float is zero

```py
reveal_type(10.0**400)  # revealed: Never
reveal_type(10**400)  # revealed: int
reveal_type(10.0**-400)  # revealed: 0.0
```

### a negative shift count

```py
reveal_type(1 << -1)  # revealed: Never
reveal_type(0 << -1)  # revealed: Never
reveal_type(1 >> -1)  # revealed: Never
```

### complex division by zero

complex literals are only written in a `.by` file (the function is never called, so the example
runs)

```by
def _():
    reveal_type(1j / 0)  # revealed: Never
    reveal_type(1 / 0j)  # revealed: Never
```

### an overflow is not a raise

the smallest 64-bit int divided by `-1` overflows a 64-bit int but not a python one, so it keeps the
ordinary type

```py
MIN = -9223372036854775807 - 1

reveal_type(MIN // -1)  # revealed: int
reveal_type(MIN % -1)  # revealed: int
```

### an operand that is not a literal

an operand that is not a literal may be a subclass that overrides the operator, so the operation
keeps its ordinary type

```py
def f(x: int):
    # error: [division-by-zero]
    reveal_type(x / 0)  # revealed: float
```

### code after a raising operation is still reachable

only a call returning `Never` ends the flow of control. `x = 1 / 0` binds `x` as `Never`, and the
code after it is still checked

```py
def f():
    # error: [division-by-zero]
    x = 1 / 0
    reveal_type(x)  # revealed: Never
    y: int = "a"  # error: [invalid-assignment]
```

## turned off

```toml
[analysis]
precise-raising-literal-operations = false
float-literal-types = true
```

### a python file infers the type the operation would produce

```py
# error: [division-by-zero]
reveal_type(1 / 0)  # revealed: float
reveal_type(1 << -1)  # revealed: int
reveal_type(10.0**400)  # revealed: int | float
```

### a `.by` file still infers `Never`

```by
def _():
    reveal_type(1 << -1)  # revealed: Never
    reveal_type(10.0 ** 400)  # revealed: Never
```
