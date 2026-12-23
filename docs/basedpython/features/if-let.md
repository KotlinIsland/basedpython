# `if let`

`if let` tests a value against a pattern, and binds the names in it:

```by
if let Shape.Circle(r) := shape:
    print(r * 2)
else:
    print("not a circle")
```

the pattern can be any that a `match` statement or [destructuring](destructuring.md) accepts,
including an `and` pattern

it can also unwrap an optional:

```by
def describe(v: int?) -> str:
    if let int(n) := v:
        return f"got {n}"
    return "nothing"
```

`elif let` works the same way, and can be mixed with ordinary conditions. the value is only
evaluated when no earlier branch was taken:

```by
if shape is Shape.Square:
    print(shape.side)
elif let Shape.Circle(r) := shape:
    print(r * 2)
else:
    print("something else")
```

## narrowing

the value is narrowed in every branch:

```by
def describe(v: int | str) -> str:
    if let int(n) := v:
        reveal_type(n)  # int
        reveal_type(v)  # int
        return f"int {n}"
    else:
        reveal_type(v)  # str
        return v
```

## names after the statement

the names in the pattern can be used after the statement. they are unbound if the pattern did
not match:

```by
if let int(n) := v:
    pass
print(n)  # error: [possibly-unresolved-reference]
```

## restrictions

- the pattern is followed by `:=`. writing `=` is a syntax error
- `Some(x)` is not a pattern. use the type of the value, as in `if let int(n) := opt`
- the target has to be python 3.10 or later
- there is no `while let`, and no guard as in `case P if cond`

`let` can still be used as a name: `if let := f():` assigns to a variable called `let`

## transpilation

the example at the top transpiles to:

```python
__by_if_let_0__ = 0
match shape:
    case Shape.Circle(r):
        __by_if_let_0__ = 1
if __by_if_let_0__ == 1:
    print(r * 2)
if __by_if_let_0__ == 0:
    print("not a circle")
del __by_if_let_0__
```
