# none-coalesce operator

`a ?? b` is `a`, or `b` when `a` is `None`:

```by
name = user.display_name ?? "anonymous"
```

transpiles to:

```python
name = __by_t_0__ if (__by_t_0__ := user.display_name) is not None else "anonymous"
```

- only `None` is replaced. an empty string, `0` and an empty list are kept
- the left side is evaluated once
- the right side is only evaluated when it is needed

when the left side is a variable, the output has no temporary name. `a ?? b` transpiles to
`a if a is not None else b`

## precedence

`??` has the same precedence as `or`, and they group from left to right. `and`, `not`,
comparisons and arithmetic bind tighter:

```by
a ?? b or c   # (a ?? b) or c
a or b ?? c   # (a or b) ?? c
a ?? b and c  # a ?? (b and c)
```

## in a comprehension

python does not allow `:=` in some places, such as the iterable of a comprehension. the output
then uses a comprehension for the temporary name:

```by
names = [n for n in user.nicknames ?? []]
```

transpiles to:

```python
names = [n for n in ([__by_t_0__ for __by_t_0__ in (user.nicknames,) if __by_t_0__ is not None] or [[]])[0]]
```

## see also

- [optional chaining](optional-chaining.md): `a?.b`, which can be combined with `??`
