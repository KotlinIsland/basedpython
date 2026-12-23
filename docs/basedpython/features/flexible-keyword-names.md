# flexible keyword argument names

the name of a keyword argument can be a dotted path or a string literal:

```by
def f(**kwargs: int): ...

f(foo.bar=1, "content-type"=2)
```

transpiles to:

```python
def f(**kwargs: int): ...

f(**{"foo.bar": 1}, **{"content-type": 2})
```

this is useful for a function that takes options with names that are not python identifiers:

```by
query.filter("user.name"=name, "created.year"=2026)
config.update(logging.level="debug")
```

## what the name can be

a dotted path is used as text, and `foo` is not looked up:

```by
f(foo.bar.baz=1)  # the key is "foo.bar.baz"
```

the escapes in a string literal are decoded:

```by
f("a\tb"=1)  # the key contains a tab
f(""=2)      # the key is ""
```

these are syntax errors:

- an f-string, a bytes literal or an implicitly concatenated string
- an expression that would have to be evaluated, such as `f(a[0]=1)` or `f(g().b=1)`
- a name that spans more than one line
- the same name twice, as in `f("a"=1, a=2)`

## checking

the name is matched like that of any other keyword argument. it goes to the parameter with
that name if there is one, and otherwise to `**kwargs`:

```by
def f(**kwargs: int): ...

f("a b"=1)    # ok
f("a b"="x")  # error: expected `int`, found `"x"`
```

for a [keyword-variadic pack](keyword-variadic.md), the name becomes the name of a field

## transpilation

each name that python cannot write becomes a mapping with one entry, in the same position:

```by
f(a, b=1, c.d=2, e=3)  # → f(a, b=1, **{"c.d": 2}, e=3)
```

a string that is a valid python name only loses its quotes:

```by
f("timeout"=1)  # → f(timeout=1)
```

python does not allow a starred argument after `**`, so a starred argument is moved to the
front. python already evaluates it before the keyword arguments, so the evaluation order is the
same:

```by
f(a.b=1, *rest)  # → f(*rest, **{"a.b": 1})
```

## formatting

the formatter keeps the quotes of a quoted name as they are written

## see also

- [keyword-variadic packs](keyword-variadic.md): typing the `**kwargs`
- [keyword arguments in subscripts](kw-subscript.md): keyword arguments in `x[...]`
