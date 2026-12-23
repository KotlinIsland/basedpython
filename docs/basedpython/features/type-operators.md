# intersection, union and negation types

| type     | also written | values                |
| -------- | ------------ | --------------------- |
| `A & B`  | `A and B`    | both an `A` and a `B` |
| `A \| B` | `A or B`     | an `A` or a `B`       |
| `not T`  |              | every value but a `T` |

## intersections

`A & B` is the type of values that are both an `A` and a `B`:

```by
def render(x: Drawable & Serializable): ...

handlers: list[HasName & HasId]
```

transpiles to:

```python
def render(x: Intersection[Drawable, Serializable]): ...

handlers: list[Intersection[HasName, HasId]]
```

`&` binds tighter than `|`, so `A & B | C` is `(A & B) | C`

`&` has this meaning in types: annotations, return types, type aliases and type arguments. in
other expressions it is python's bitwise operator:

```by
x = A & B  # bitwise and
a: A & B   # an intersection
```

`Intersection` is defined in the output, because python has no intersection type

## `or` and `and`

`A or B` is the union of `A` and `B`, and `A and B` is their
[intersection](#intersections):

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

### where `or` and `and` are types

`or` and `and` are types in annotations, return types, type aliases and type arguments. in other
expressions they are the ordinary operators:

```by
x = a or b
a: A or B
```

### converting python

[`by transpile --reverse`](../cli-reference.md) writes `Intersection[A, B]` as `A & B`, and
keeps `A | B`

## negations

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

### precedence of `not`

`not` applies to everything after it that is joined with `|` or `&`. `or` and `and` bind looser
than `not`. use parentheses to negate only one part:

| basedpython        | python            |
| ------------------ | ----------------- |
| `not int`          | `Not[int]`        |
| `not int \| str`   | `Not[int \| str]` |
| `(not int) \| str` | `Not[int] \| str` |
| `not int or str`   | `Not[int] \| str` |
| `list[not int]`    | `list[Not[int]]`  |

### where `not` is a type

`not` is a negation type in annotations, return types, type aliases, bounds and type arguments.
in other expressions it is the ordinary `not`
