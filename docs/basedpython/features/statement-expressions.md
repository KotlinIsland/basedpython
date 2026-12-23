# statement expressions

`if`, `match`, `for`, `while` and `try` can be used as expressions. the value is the last
expression of the branch that runs:

```by
direction = match command:
    case "up":
        1
    case "down":
        -1
    case _:
        0
```

the type is the union of the types of the branches, which is `1 | -1 | 0` for `direction`

`raise`, `return`, `break` and `continue` are expressions too. they have no value, and their type
is `Never`

every path has to produce a value. when one does not, it is an error
(`non-exhaustive-statement-expression`)

## `if`

```by
label = if count == 0:
    "none"
elif count == 1:
    "one"
else:
    "many"
```

an `if` expression needs an `else`

a branch can contain other statements before its value:

```by
scaled = if noisy:
    log("scaling")
    value * 2
else:
    value
```

## `match`

```by
size = match shape:
    case Circle(r):
        3.14 * r * r
    case Square(s):
        s * s
```

the cases have to cover the type of the subject, or there has to be a `case _`

## `for` and `while`

the value of a loop is given to `break`:

```by
first_even = for n in numbers:
    if n % 2 == 0:
        break n
else:
    -1
```

the `else` clause runs when the loop finishes without a `break`, and gives the value for that
case. a loop expression without an `else` is an error

a `break` in a nested loop belongs to the nested loop, as usual. `break` with a value is a syntax
error in a loop that is not used as an expression

## `try`

the value is the last expression of the `try` block, or of the handler that catches the exception:

```by
port = try:
    int(raw)
except ValueError:
    8080
```

with an `else` clause, the value comes from the `else` clause instead of the `try` block:

```by
at = try:
    found = text.index("=")
except ValueError:
    -1
else:
    found + 1
```

the last expression of a `finally` clause is never the value

a handler has to end with an expression, or leave the statement, for example with `raise`

## `raise`, `return`, `break` and `continue`

these can be used where a value is missing:

```by
def lookup(table: dict[str, int], key: str) -> int:
    return table.get(key) ?? raise KeyError(key)

def parse_port(raw: str?) -> int:
    text = raw ?? return 0
    return int(text)
```

the type of `table.get(key) ?? raise ...` is `int`, because `raise` is `Never`

`break` and `continue` can be used in the same way in a loop:

```by
def total(rows: list[str]) -> int:
    sum = 0
    for row in rows:
        amount = parse(row) ?? continue
        sum += amount
    return sum
```

## nesting

when a branch ends with another compound statement, the value of that statement is used:

```by
kind = if isinstance(x, str):
    match len(x):
        case 0:
            "empty"
        case _:
            "text"
else:
    "other"
```

## where they can appear

a statement expression with a block has to be the whole value of its statement, and that statement
has to be the first on its line:

```by
a = match x:  # ok
    case _:
        1

a = 1 + match x:  # error: must be the whole value of its statement
    case _:
        1
```

`return`, `break` and `continue` can also be used as an operand of `and`, `or`, `??`, a conditional
expression or `:=`, when that is the value of the statement:

```by
value = maybe() ?? return
value = maybe() ?? continue
value = cached or return
value = (found := lookup() ?? return)
```

anywhere else, such as in a call argument, in a list, as an operand of `+` or in the header of a
compound statement, they are a syntax error

`raise` can be used anywhere in an expression. the parts before it are evaluated, and the parts
after it are not:

```by
print("before", raise Missing())
value = x if x > 0 else raise ValueError(x)
key = lambda item: item.key ?? raise Missing()
```

## transpilation

a statement expression transpiles to the statement, with the assignment after it:

```by
a = match command:
    case "up":
        1
    case _:
        0
```

transpiles to:

```python
match command:
    case "up":
        __by_stmt_expr_0__ = 1
    case _:
        __by_stmt_expr_0__ = 0
a = __by_stmt_expr_0__
```

`break value` becomes an assignment followed by `break`. a `raise`, `return`, `break` or `continue`
that is an operand becomes an `if`:

```by
v = table.get(k) ?? raise KeyError(k)
```

transpiles to:

```python
__by_stmt_expr_0__ = table.get(k)
if __by_stmt_expr_0__ is None:
    raise KeyError(k)
v = __by_stmt_expr_0__
```

a `raise` in any other position becomes a call, so its traceback has one more frame, in
`_by_runtime.py`:

```by
print(raise TypeError)
```

transpiles to:

```python
print(_by_raise(TypeError))
```
