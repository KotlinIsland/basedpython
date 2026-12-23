# casts

`<value> cast <type>` treats a value as a wider type:

```by
b = a cast object
```

nothing is checked at runtime: this transpiles to `b = a`

the value has to already be of the target type. narrowing, such as from `object` to `int`, is an
error (`unsound-cast`):

```by
def f(a: object):
    b = a cast int  # error: cast from `object` to `int` is not a widening
```

to narrow, use [`cast!`](#cast-raise-on-a-mismatch) or [`cast?`](#cast-none-on-a-mismatch), which check the
value at runtime. `cast!` raises when it does not match, and `cast?` gives `None`:

```by
def f(a: object):
    b = a cast! int   # int, raises on a mismatch
    c = a cast? int   # int | None
```

## as part of an expression

```by
b = a cast int | str             # cast to int | str
f(a cast object)                 # f(a cast to object)
```

the result has the target type, so with an `a: int`, `b` is `int | str`

## what counts as a widening

these are allowed:

- a cast to a supertype, such as `int` to `object`
- a cast to a union containing the value's type
- a cast to the value's own type

these are errors:

- a cast to a subtype, such as `object` to `int`
- a cast between unrelated types, such as `int` to `str`
- a cast from `Any`, because nothing is known about the value

the fix for `unsound-cast` replaces `cast` with `cast!`

## `cast!`: raise on a mismatch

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

## `cast?`: none on a mismatch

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

## other rules of checked casts

- the value is evaluated once: `g() cast! int` calls `g()` once
- there is no runtime check when the value is already of the target type. `x cast! int` on
    an `int` transpiles to `x`
- the target has to exist where the cast runs. a class imported only under
    `if TYPE_CHECKING:`, or only on some paths, is an error
    ([`erased-type-check`](types-at-runtime.md#the-erased-type-check-error))

## scope

`cast`, `cast!` and `cast?` are syntax errors in a `.py` file. `cast` is still usable as a name in a `.by`
file, as in `cast = 5` and `cast(int, a)`
