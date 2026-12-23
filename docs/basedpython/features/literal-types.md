# literal types

a literal can be used as a type:

```by
mode: 1 | 2 | 3
status: "ok" | "error"
flag: True
result: 1 | 2 | int
```

transpiles to:

```python
mode: Literal[1, 2, 3]
status: Literal["ok", "error"]
flag: Literal[True]
result: Literal[1, 2] | int
```

this works for integers, strings, bytes, `True`, `False`, floats and complex numbers

## floats and complex numbers

python's `Literal` does not allow floats and complex numbers, so they transpile to `float` and
`complex`:

```by
ratio: 1.5
scale: int | 2.5
```

transpiles to:

```python
ratio: float
scale: int | float
```

to keep the literal in the output, set `float-literals`:

```toml
[tool.basedpython.lowering]
float-literals = "literal"
```

the example then transpiles to:

```python
ratio: Literal[1.5]
scale: int | Literal[2.5]
```

this runs, but other type checkers report an error for it

## where it applies

literals are types in annotations, return types, type aliases and type arguments. for example,
`list["a"]()` is a list of the string `"a"`

in python, a string there is a forward reference. in a `.by` file a
[forward reference](forward-references.md#outside-an-annotation) is written without quotes

literals keep their usual meaning in:

- other expressions, including a lookup such as `Colour["Red"]` on an enum
- the metadata of `Annotated[T, metadata]`

## inlay hints

inlay hints in a `.by` file show a literal type without `Literal`:

```by
a⟨: 1⟩ = 1
```

## see also

- [float literal types](float-literals.md): infinity and not-a-number
