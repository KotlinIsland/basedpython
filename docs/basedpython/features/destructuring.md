# destructuring

a `match` pattern can be used in a `let` statement, a `for` target, a `with` item or a
parameter, and binds the names in it:

```by
def area(Rect(w, h): Rect) -> int:
    return w * h

def report(shapes: list[Rect]):
    for Rect(w, h) in shapes:
        print(w * h)

def load(path: str) -> int:
    with open_config(path) as Config(size):
        return size

def first_word(text: str) -> str:
    let [word, *rest] := text.split() else:
        return ""
    return word
```

## the `let` statement

a destructuring `let` uses `:=`, and an optional `else` block. the names it binds can be
used in the rest of the enclosing scope:

```by
let Point(x, y) := origin
print(x, y)
```

`let x = 1`, with `=`, is a [read-only declaration](modifiers.md). using `=` with a
pattern is a syntax error:

```by
let Point(x, y) = p  # error: a destructuring `let` binds with `:=`, not `=`
```

`let` can still be used as a name, as in `let = 5` and `let(x)`

## a `let` must match

a pattern that may not match the value is an error (`refutable-destructuring`):

```by
def f(v: int | str):
    let int(n) := v  # error: this pattern may not match `int | str`
```

handle the failure with an `else` block:

```by
def f(v: int | str) -> int:
    let int(n) := v else:
        return 0
    return n
```

the block has to leave the scope, with `return`, `raise`, `break`, `continue` or a call
that never returns

a pattern that matches every value of the subject's type needs no `else`:

```by
def f(p: Point):
    let Point(x, y) := p  # `Point(x, y)` matches every `Point`
```

a subject of unknown type is not reported:

```by
def f(points):  # unannotated: the element type is `Unknown`
    let Point(x, y) := points[0]  # no error
```

## any pattern destructures

every kind of `match` pattern can be used:

```by
let (number, text) := pair
let [first, *rest] := items
let {"size": size} := config
let Circle(radius) := shape else:
    raise TypeError
let int(n) | float(n) := scalar else:
    raise TypeError
```

## `and` patterns

`P and Q` matches a value that matches both patterns, and binds the names of both. it
binds tighter than `|`, so `A() and B() | C()` is `(A() and B()) | C()`:

```by
match shape:
    case Circle(r) and Named(name):
        print(name, r)
    case _:
        pass
```

each pattern sees the type as narrowed by the ones before it. two of them cannot bind the
same name, so `Point(x) and Point(x)` is a syntax error

an `and` pattern cannot be inside an alternative of a `|`

## `for`, `with` and parameters

a `for` target or `with` item that python accepts keeps its python meaning, as in
`for a, b in pairs`. anything else is a pattern, as in `for Point(x, y) in ps`

a destructuring parameter needs an annotation, and is positional-only:

```by
def area(Rect(w, h): Rect) -> int:  # `area(rect)`, never `area(rect=…)`
    return w * h
```

it cannot be used in the [`init(...)` shorthand](init-method.md), where each parameter
becomes a field

## one statement per line

a destructuring `let` has to be the only statement on its line. transpiling fails
otherwise:

```by
if q: let int(n) := p             # error
print("before"); let int(n) := p  # error
let int(n) := p; print("after")   # error
```

## transpilation

`let Point(x, y) := origin` transpiles to a `match` with one case:

```python
match origin:
    case Point(x, y):
        pass
```

with an `else` block, a temporary records whether the pattern matched:

```by
def f(v: int | str) -> int:
    let int(n) := v else:
        return 0
    return n
```

transpiles to:

```python
def f(v: int | str) -> int:
    __by_let_0__ = 0
    match v:
        case int(n):
            __by_let_0__ = 1
    if __by_let_0__ == 0:
        return 0
    del __by_let_0__
    return n
```

a `for` target, `with` item or parameter is bound to a temporary, which is matched at the
start of the body and then deleted:

```python
for __by_destructure_0__ in points:
    match __by_destructure_0__:
        case Point(x, y):
            pass
    del __by_destructure_0__
    print(x, y)
```

python has no `and` pattern, so each part of one becomes a nested `match`

these use `match`, so destructuring needs python 3.10 or later

## limitations

- there is no `while let`
- a `let` cannot have a guard
- comprehension targets and lambda parameters cannot be patterns
