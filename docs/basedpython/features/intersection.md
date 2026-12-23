# intersection types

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

[`and`](or-and-types.md) can be used in place of `&`

`&` has this meaning in types: annotations, return types, type aliases and type arguments. in
other expressions it is python's bitwise operator:

```by
x = A & B  # bitwise and
a: A & B   # an intersection
```

`Intersection` is defined in the output, because python has no intersection type
