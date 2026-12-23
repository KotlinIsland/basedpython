# checked cast

`cast!` and `cast?` narrow a value to a type and check it at runtime. when the
value does not match, `cast!` raises `TypeError` and `cast?` gives `None`. to widen a
value, use [`cast`](cast.md)

## `cast!`

`<value> cast! <type>` has the target type, and raises when the value does not match:

```by
def f(a: object):
    b = a cast! int
    print(b)

f(1)    # prints 1
f("x")  # raises TypeError: cast to int failed: value is str
```

transpiles to:

```python
def _checked_cast(_v, _t):
    if not isinstance(_v, _t):
        raise TypeError(
            f"cast to {getattr(_t, '__name__', _t)} failed: value is {type(_v).__name__}"
        )
    return _v

def f(a: object):
    b = _checked_cast(a, int)
    print(b)
```

## `cast?`

`<value> cast? <type>` is the value when it matches and `None` otherwise, so its type
is `<type> | None`:

```by
def f(a: object):
    b = a cast? int
    reveal_type(b)  # revealed: int | None

f(1)    # b is 1
f("x")  # b is None
```

transpiles to `b = _try_cast(a, int)`, with the helper:

```python
def _try_cast(_v, _t):
    return _v if isinstance(_v, _t) else None
```

## generic targets

a user-defined generic is checked with its type arguments, following the variance of each
type parameter. `x cast! A[int]` rejects a value made with `A[str](…)`. an instance that
does not record its type arguments is only checked to be an `A`

a builtin such as `list` does not record its type arguments, so `a cast! list[int]` only
checks that the value is a `list`, and `erased-cast-argument` warns about the `[int]`. a
subclass that fixes the arguments, such as `class Names(list[str])`, is rejected

in a union, each member is checked this way

## other rules

- the value is evaluated once: `g() cast! int` calls `g()` once
- there is no runtime check when the value is already of the target type. `x cast! int` on
    an `int` transpiles to `x`
- the target has to exist where the cast runs. a class imported only under
    `if TYPE_CHECKING:`, or only on some paths, is an error
    ([`erased-type-check`](parametric-type-tests.md#the-erased-type-check-error))
- both operators are syntax errors in a `.py` file
