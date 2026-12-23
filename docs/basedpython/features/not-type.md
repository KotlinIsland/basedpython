# negation types

`not T` is the type of every value that is not a `T`:

```by
def f(x: not int) -> None: ...

f("a")
f(1)  # error: [invalid-argument-type]
```

transpiles to:

```python
def f(x: Not[int]) -> None: ...
```

`Not` is defined in the output

## precedence

`not` applies to everything after it that is joined with `|` or `&`. `or` and `and` bind looser
than `not`. use parentheses to negate only one part:

| basedpython        | python            |
| ------------------ | ----------------- |
| `not int`          | `Not[int]`        |
| `not int \| str`   | `Not[int \| str]` |
| `(not int) \| str` | `Not[int] \| str` |
| `not int or str`   | `Not[int] \| str` |
| `list[not int]`    | `list[Not[int]]`  |

## where it applies

`not` is a negation type in annotations, return types, type aliases, bounds and type arguments.
in other expressions it is the ordinary `not`

## see also

- [`or` and `and` types](or-and-types.md)
- [intersection types](intersection.md)
