# unique loop bindings

each iteration of a `for` loop has its own variable, so a function made in the loop keeps the value of its iteration:

```by
def main():
    fns: list[() -> None] = []
    for i in [1, 2, 3]:
        fns.append(lambda: print(i))
    for fn in fns:
        fn()
```

this prints `1`, `2`, `3`. in python it prints `3`, `3`, `3`, because all of the functions share one variable

comprehensions work the same way:

```by
fns = [lambda: i for i in [1, 2, 3]]
assert [fn() for fn in fns] == [1, 2, 3]
```

and so does each name in the target of a loop, including one that is [destructured](destructuring.md):

```by
for left, right in pairs:
    fns.append(lambda: (left, right))

for Point(x, y) in points:
    fns.append(lambda: (x, y))
```

## what is captured

a lambda, a generator expression, a `def` and a method of a class in the loop all capture the loop variables that they
read. this includes a read in the [default value](mutable-defaults.md) of a parameter

a name that the function binds itself is not captured:

```by
for i in items:
    fns.append(lambda i: i)    # the parameter
    fns.append(lambda i=i: i)  # also works, as in python
```

a name that is assigned through `nonlocal` or `global` is not captured, so the assignment changes the outer variable:

```by
def sum_items(items: list[int]) -> int:
    total = 0
    for i in items:
        def bump():
            nonlocal total
            total += i
        bump()
    return total
```

the value is captured where the function is written. if the loop variable is assigned again later in the same iteration,
the function does not see it

## what stays python's

these work as they do in python:

- a function made in a `while` loop
- a name that is assigned in the body of the loop, and is not the target
- a function made in the `else` clause of a loop, which reads the final value
- a generator expression that contains `:=`
- a `def` in a loop at module level. a lambda in the same place does capture the value. move the loop into a function, such
    as [`main`](main-function.md), to capture it in the `def` as well
- a [trailing lambda](trailing-lambdas.md) block, or a [property accessor](properties.md)

the lint rule `B023` reports a `def` at module level or a property accessor that reads a loop variable. for a trailing
lambda, the type checker reports `escaping-loop-variable` when the function that takes it is not
[`local` or `once`](local-lifetimes.md)

## transpilation

a lambda or a generator expression is wrapped in another lambda:

```python
fns.append((lambda i: lambda: print(i))(i))
```

a `def` gets a decorator, below any others that it has:

```python
for i in items:
    @app.get(i)
    @_by_loop_bind(i=i)
    def handler():
        return i
```

the name, docstring, defaults, annotations and attributes of the function are kept

## turning it off

`--no-unique-loop-bindings` turns it off, for `by run`, `by build`, `by compile` and `by transpile`:

```sh
by run --no-unique-loop-bindings main
```
