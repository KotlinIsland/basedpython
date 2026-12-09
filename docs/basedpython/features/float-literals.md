# infinity and not-a-number float literals

python has no literal syntax for the special floating-point values, so they have
no literal *type* either — an annotation cannot say "this is infinity". basedpython
adds three special float-literal types, written as attributes of `float`:

```by
def clamp(lo: -float.inf, hi: float.inf) -> None:
    ...
```

transpiles to:

```python
def clamp(lo: float, hi: float) -> None:
    ...
```

## the literal types

- `float.inf` — positive infinity
- `-float.inf` — negative infinity
- `float.nan` — not-a-number

they exist only in **type positions**. the transpiler erases each to plain `float`
in the emitted python, since the runtime has no spelling for them

bound as parameters so the inferred type can be revealed:

```by
def f(pos: float.inf, neg: -float.inf, nan: float.nan) -> None:
    reveal_type(pos)  # revealed: inf
    reveal_type(neg)  # revealed: -inf
    reveal_type(nan)  # revealed: nan
```

## each is a subtype of `float`

a special float literal is assignable to `float`, but a plain `float` is not
assignable back to the literal — same direction as any literal-to-base relation:

```by
def f(inf: float.inf, x: float) -> None:
    a: float = inf
    b: float.inf = x  # error: [invalid-assignment]
```

## infinities keep their sign

`float.inf` and `-float.inf` are distinct types — a positive infinity is not a
negative one:

```by
def f(pos: float.inf) -> None:
    neg: -float.inf = pos  # error: [invalid-assignment]
```

## nan is signless

a nan carries no sign, so `-float.nan` is the same type as `float.nan`:

```by
def f(nan: float.nan) -> None:
    also_nan: -float.nan = nan
    reveal_type(also_nan)  # revealed: nan
```

## type-position only

these are *types*, not values. python's runtime `float` has no `inf` / `nan`
attribute, so writing `float.inf` in a value position is rejected by the checker
and would fail at runtime — use the standard library (`math.inf`, `math.nan`, or
`float("inf")`) for the actual values:

```by
x: float = float.inf  # error: [unresolved-attribute]
```

## inferred from a `float(...)` call

`float("inf")` is the way to *write* the value, so a call with literal arguments
infers the literal type that value has — the two spellings meet up:

```by
a = float("inf")
reveal_type(a)  # revealed: inf

b: float.inf = float("inf")
c: -float.inf = float("-inf")
d: float.nan = float("nan")
```

this is not limited to the special values: any literal argument the constructor
can convert folds to the float it constructs

```by
reveal_type(float())  # revealed: 0.0
reveal_type(float("1.5"))  # revealed: 1.5
reveal_type(float(2))  # revealed: 2.0
```

a call the checker cannot evaluate — a non-literal argument, a starred argument,
or a string spelling it declines to parse (python also accepts underscores and
surrounding whitespace) — constructs an ordinary `float`

```by
def f(x: str) -> None:
    reveal_type(float(x))  # revealed: final float
    reveal_type(float("1_000.5"))  # revealed: final float
```

## in python files

a `.py` file infers float literals too, and folds arithmetic over them to the
float python computes, so the value a python module computes is the type it
reads back:

```python
reveal_type(1.5)  # 1.5
reveal_type(1 / 2)  # 0.5
reveal_type(float("inf"))  # inf
```

the type cannot be written in a `.py` annotation, since python's typing has no
literal type for a float, and where an inferred type is widened, as a class
attribute or a list element is, a float literal widens as far as `float` does in
that file: to `int | float` under the typing spec's numeric special case, and to
`float` under `analysis.strict-float`

```python
class Config:
    rate = 0.5

reveal_type(Config().rate)  # int | float
```

the file that decides is the one doing the widening, wherever the literal was
written. a python class attribute set to a `.by` constant is `int | float`, and
a `.by` class attribute, or one in a module under `strict-float`, set to a
python constant is `float`

under the `ty-compatible` preset, or with

```toml
[tool.ty.analysis]
float-literal-types = false
```

a `.py` float literal is inferred as `float`. complex literals keep their
literal types in `.by` files only
