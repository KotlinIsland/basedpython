# precise raising literal operations

an operation on literals that raises at runtime is `Never`

```python
reveal_type(1 / 0)        # Never
reveal_type(1 << -1)      # Never
reveal_type(10.0 ** 400)  # Never
```

`Never` is the precise answer: the operation never produces a value. its ordinary type is the one it
would produce were it to return, so `1 / 0` would be `float`, though it only ever raises
`ZeroDivisionError`

the operations that raise are:

- `/`, `//` and `%` by zero, for an int or a float, and `/` by zero for a complex
- an int or a float zero to a negative power
- a float power too large for a float, which raises `OverflowError`
- a shift by a negative count, which raises `ValueError`

an int that overflows does not raise, so `10 ** 400` is `int`, and only operands with literal types
count: `x / 0` with `x: int` may reach a subclass's `__truediv__`, so it keeps its ordinary type. a
float operation in a `.py` file needs the float literal types
[`float-literal-types`](float-literals.md#in-python-files) gives it

symbolic type arithmetic folds the same way, so `Array[Dim // 0]` specialized at `Dim = 5` is
`Array[Never]`

## the code after it is still reachable

a call returning `Never` ends the flow of control. a raising operation does not, so the code after
it is still checked

```python
def f():
    x = 1 / 0
    reveal_type(x)   # Never
    y: int = "a"     # error: [invalid-assignment]
```

`division-by-zero` reports a division by zero as it did before

## configuration

this is always on in a `.by` file. in a `.py` file it is on by default, and off under the
`ty-compatible` preset. to turn it off

```toml
[analysis]
precise-raising-literal-operations = false
```

## related

- [precise unsolved type variables](precise-unsolved-typevars.md) — `Never` where a call leaves a
    type variable unsolved
- [infinity and nan float literals](float-literals.md) — the float literals these operations fold
    to when they do not raise
