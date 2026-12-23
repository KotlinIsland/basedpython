# tuple member access

`expr.N` reads the element at position `N` of a tuple:

```by
pair = (1, 2)
first = pair.0
second = pair.1
```

transpiles to:

```python
pair = (1, 2)
first = pair[0]
second = pair[1]
```

it works on any expression that is a tuple, and can be combined with attributes, calls and subscripts:

```by
x = (1, 2).0
nested = (1, (2, 3)).1.0
attr = pair.0.bit_length()
sliced = matrix.0[k]
```

transpiles to:

```python
x = (1, 2)[0]
nested = (1, (2, 3))[1][0]
attr = pair[0].bit_length()
sliced = matrix[0][k]
```

`N` has to be a whole number. use `pair[-1]` for a negative index or a slice

see also [keyword arguments in subscripts](kw-subscript.md)
