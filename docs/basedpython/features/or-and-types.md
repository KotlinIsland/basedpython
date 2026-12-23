# `or` and `and` types

`A or B` is the union of `A` and `B`, and `A and B` is their
[intersection](intersection.md):

```by
def parse(raw: str or bytes) -> int or None: ...

handlers: list[HasName and HasId]

cb: A and B or C
```

transpiles to:

```python
def parse(raw: str | bytes) -> int | None: ...

handlers: list[Intersection[HasName, HasId]]

cb: Intersection[A, B] | C
```

they mean the same as `A | B` and `A & B`, and the two forms can be mixed. `and` binds tighter
than `or`:

| basedpython      | python                    |
| ---------------- | ------------------------- |
| `A and B or C`   | `Intersection[A, B] \| C` |
| `(A or B) and C` | `Intersection[A \| B, C]` |
| `A & B and C`    | `Intersection[A, B, C]`   |

## where it applies

`or` and `and` are types in annotations, return types, type aliases and type arguments. in other
expressions they are the ordinary operators:

```by
x = a or b
a: A or B
```

## converting python

[`by transpile --reverse`](../cli-reference.md) writes `Intersection[A, B]` as `A & B`, and
keeps `A | B`
