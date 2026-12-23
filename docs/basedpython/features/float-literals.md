# float literal types

a float literal has a literal type. infinity and not-a-number, which python has no literal
for, are written as `float.inf`, `-float.inf` and `float.nan`:

```by
def clamp(lo: -float.inf, hi: float.inf):
    ...
```

transpiles to:

```python
def clamp(lo: float, hi: float):
    ...
```

## the special types

| type         | value             |
| ------------ | ----------------- |
| `float.inf`  | positive infinity |
| `-float.inf` | negative infinity |
| `float.nan`  | not-a-number      |

they are shown as `inf`, `-inf` and `nan`:

```by
def f(pos: float.inf, neg: -float.inf, nan: float.nan):
    reveal_type(pos)  # revealed: inf
    reveal_type(neg)  # revealed: -inf
    reveal_type(nan)  # revealed: nan
```

each one is a subtype of `float`:

```by
def f(inf: float.inf, x: float):
    a: float = inf
    b: float.inf = x  # error: [invalid-assignment]
```

`float.inf` and `-float.inf` are different types. `-float.nan` is the same type as
`float.nan`:

```by
def f(pos: float.inf, nan: float.nan):
    neg: -float.inf = pos  # error: [invalid-assignment]
    also_nan: -float.nan = nan
```

they can only be used as types. for the values, use `math.inf`, `math.nan` or `float("inf")`:

```by
x: float = float.inf  # error: [missing-attribute]
```

## `float(...)` calls

a call of `float` with a literal argument has the literal type of its result:

```by
a = float("inf")
reveal_type(a)  # revealed: inf

b: float.inf = float("inf")
c: -float.inf = float("-inf")
d: float.nan = float("nan")

reveal_type(float())  # revealed: 0.0
reveal_type(float("1.5"))  # revealed: 1.5
reveal_type(float(2))  # revealed: 2.0
```

otherwise the result is an ordinary `float`. that includes a string with underscores or
surrounding whitespace:

```by
def f(x: str):
    reveal_type(float(x))  # revealed: final float
    reveal_type(float("1_000.5"))  # revealed: final float
```

## in python files

floats in a `.py` file have literal types too, and so does the result of arithmetic on them:

```python
reveal_type(1.5)  # 1.5
reveal_type(1 / 2)  # 0.5
reveal_type(float("inf"))  # inf
```

these types cannot be written in a `.py` annotation. complex numbers only have literal types
in `.by` files

where a literal type is widened, as for a class attribute or a list element, a float in a
`.py` file widens to `int | float`:

```python
class Config:
    rate = 0.5

reveal_type(Config().rate)  # int | float
```

it widens to `float` in a `.by` file, and in a `.py` file with the `strict-float` option. what
matters is the file that does the widening, and not the file that the literal comes from

to infer float literals in `.py` files as `float`, turn off `float-literal-types`. it is also
off under the `ty-compatible` [preset](../configuration.md#the-preset):

```toml
[tool.basedpython.analysis]
float-literal-types = false
```
