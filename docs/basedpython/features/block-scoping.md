# block scoping

a variable declared with `let` or `var` inside a block can only be used in that block:

```by
if flag:
    let a = 1
    print(a)

print(a)  # error: `a` is not in scope here
```

block scoping is a rule of the type checker. the transpiled python is the same with or
without it, and python has no block scopes:

```python
if flag:
    a: Final = 1
    print(a)

print(a)
```

## each clause is a block

each clause of a compound statement is its own block: an `if` body and its `else`, a
loop body and its `else`, every `except` and `finally`, every `match` case

```by
def f(flag: bool):
    if flag:
        let a = 1
    else:
        print(a)  # error: `a` is not in scope here
```

two branches that declare the same name declare two variables:

```by
def f(flag: bool) -> int:
    if flag:
        let a = 1
    else:
        let a = 2
    return a  # error: `a` is not in scope here
```

to carry a value out of a branch, declare it where it is used:

```by
def f(flag: bool) -> int:
    let a = 1 if flag else 2
    return a
```

the body of a function, a module or a class is not a block. a declaration there is
visible for the rest of the body

## plain assignments

a plain assignment binds for the whole enclosing function or module, as in python:

```by
def f(flag: bool) -> int:
    if flag:
        a = 1
    else:
        a = 2
    return a
```

## leaving a block early

a declaration is also out of scope after a `break`, a `continue` or a raised exception
leaves the block:

```by
def f() -> int:
    while True:
        let a = 1
        break

    return a  # error: `a` is not in scope here
```

## loop bodies

each iteration of a loop declares the variables in its body again, so a `let` can be
assigned once per iteration:

```by
def f(lines: list[str]):
    for line in lines:
        let width
        width = len(line)
        print(width)
```

a `let` declared outside the loop can only be assigned once in total, so assigning it in
the body is an error (`invalid-assignment`):

```by
def f(lines: list[str]):
    let width
    for line in lines:
        width = len(line)  # error: read-only symbol `width` cannot be reassigned
```

## turning it off

block scoping is on by default. `analysis.block-scoped-declarations` turns it off, and a
declaration then binds for the whole enclosing scope, as a plain assignment does:

```toml
[tool.basedpython.analysis]
block-scoped-declarations = false
```

## requiring a declaration

the `implicit-declaration` rule reports a variable that is assigned without being declared
with `let` or `var`. it is off by default:

```toml
[tool.basedpython.rules]
implicit-declaration = "error"
```

```by
count = 0  # error: [implicit-declaration]
count = count + 1  # error: [implicit-declaration]
```

one declaration fixes both:

```by
var count = 0
count = count + 1
```

these are not reported:

- an assignment in a class body, where `x: int` declares a field
- an assignment to an attribute, a subscript or the items of an unpacking
- a `.byi` stub

see [modifiers](modifiers.md) for what `let` and `var` declare
