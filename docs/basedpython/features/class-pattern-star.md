# starred wildcards in class patterns

`*_` in a class pattern skips positions, so the patterns after it match the last ones:

```by
class Line:
    __match_args__ = ("start", "mid", "stop", "end")

match line:
    case Line(a, *_, b):
        print(a, b)  # line.start and line.end
```

transpiles to:

```python
match line:
    case Line(a, _, _, b):
        print(a, b)
```

a class pattern's positions are the names in the class's `__match_args__`, in order

## where the star can go

the star can be anywhere among the positional subpatterns, once per class pattern. a second
one is a syntax error:

```by
case Line(*_, b)          # b reads the last position
case Line(a, *_, b, c)    # b and c read the last two
case Line(*_, a, *_, b)   # rejected: only one starred subpattern
```

like any positional subpattern, it comes before the keyword ones:

```by
case Line(a, *_, mid=m)
```

## the star cannot capture

only `*_` is allowed. `case Line(a, *rest)` is a syntax error

## a trailing star

a star at the end has no effect, because python lets a class pattern leave out trailing
positions. it is removed from the transpiled pattern:

```by
case Line(a, *_)
```

transpiles to:

```python
case Line(a)
```

`case Line(*_)` becomes `case Line()`, which matches any `Line`

## when the number of positions is unknown

a subpattern after the star needs the length of `__match_args__` to be known. it is an error
(`invalid-match-pattern`) when `__match_args__` is typed `tuple[str, ...]` or is defined
conditionally:

```by
class Variadic:
    __match_args__: tuple[str, ...] = ()

case Variadic(a, *_, b)  # error: cannot place `*_`
```

a trailing star is allowed on such a class

## where it works

the star works in every class pattern: in a `match` case, a [`let`](destructuring.md), an
[`if let` clause](if-let.md), a `for` target or a parameter
