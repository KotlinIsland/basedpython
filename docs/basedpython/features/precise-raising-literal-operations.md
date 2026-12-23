# precise raising literal operations

an operation on literals that always raises an exception has the type `Never`:

```python
reveal_type(1 / 0)  # Never
reveal_type(1 << -1)  # Never
reveal_type(10.0 ** 400)  # Never
```

without this feature the type is that of a successful operation, such as `float` for `1 / 0`

the operations are:

- `/`, `//` and `%` by zero on an `int` or a `float`, and `/` by zero on a `complex`
- an `int` or `float` zero to a negative power
- a `float` power that is too large, which raises `OverflowError`
- a shift by a negative count, which raises `ValueError`

both operands need to have literal types. `x / 0` with `x: int` is a `float`, because a subclass of
`int` can define its own division. in a `.py` file, float operations also need
[`float-literal-types`](float-literals.md#in-python-files)

[symbolic type operations](symbolic-type-ops.md) work the same way: `Array[Dim // 0]` with `Dim` as
`5` is `Array[Never]`

## reachability

the code after the operation is still checked, unlike the code after a call that returns `Never`:

```python
def f():
    x = 1 / 0  # error: division-by-zero
    reveal_type(x)  # Never
    y: int = "a"  # error: invalid-assignment
```

## configuration

this is always on in `.by` files. in `.py` files it is on by default, and off under the
`ty-compatible` [preset](../configuration.md#the-preset). to turn it off:

```toml
[tool.basedpython.analysis]
precise-raising-literal-operations = false
```

## see also

- [precise unsolved type variables](precise-unsolved-typevars.md)
- [infinity and nan float literals](float-literals.md)
