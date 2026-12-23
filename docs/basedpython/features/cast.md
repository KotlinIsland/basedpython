# cast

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

to narrow, use [`cast!` or `cast?`](checked-cast.md), which check the value at runtime. `cast!`
raises when it does not match, and `cast?` gives `None`:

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

## scope

the `cast` operator is a syntax error in a `.py` file. `cast` is still usable as a name in a `.by`
file, as in `cast = 5` and `cast(int, a)`
