# template literal types

an f-string can be used as a type. it contains every string that matches the pattern:

```by
a: f"asdf{int}fdsa" = "asdf5fdsa"  # ok
b: f"asdf{int}fdsa" = "asdfXfdsa"  # error
```

each `{}` contains a type, and stands for the text that `str()` gives for a value of the type:

```by
path: f"/{str}" = "/home"
version: f"v{int}.{int}" = "v1.20"
flag: f"--{str}={bool}" = "--debug=True"
```

- `int` can have a leading `-`, but no leading zeros. `"a07b"` does not match `f"a{int}b"`
- `Character` is one [character](character.md) as a reader sees it
- a type whose text is not known, such as `object`, matches any string

the type in `{}` cannot have a conversion or a format spec (`invalid-type-form`)

## simplification

a type with a fixed set of texts is replaced by them:

```by
type Name = "foo" | "bar"

a: f"a{1}b"         # "a1b"
b: f"a{1 | 2}b"     # "a1b" | "a2b"
c: f"{bool}"        # "True" | "False"
d: f"the {Name}"    # "the foo" | "the bar"
e: f"{str}"         # str
```

## assignability

a pattern can be used where another is expected when every string of the first matches the second:

```by
def f(x: f"a{int}b", y: f"a{str}b"):
    ok: f"a{str}b" = x
    no: f"a{int}b" = y  # error
```

when the type checker cannot tell whether one pattern includes the other, it is an error

a pattern is a `str`, and has all of its methods:

```by
def f(a: f"x{int}"):
    b: str = a
    a.upper()  # str
```

## f-string values

an f-string value has the type of its pattern:

```by
def route(path: f"/{str}") -> f"{str}-ok":
    return f"{path}-ok"

def f(name: str, n: int):
    a = f"hello {name}"  # f"hello {str}"
    b = f"asdf_{n}"      # f"asdf_{int}"
```

in a new list it becomes a `str`, as a string literal does:

```by
def f(n: int):
    xs = [f"a{n}"]  # list[str]
```

a value with a conversion or a format spec is a `str`:

```by
def g(n: int) -> f"v{int}":
    return f"v{n:>3}"  # error: the value is a `str`
```

## narrowing

`==` narrows a pattern:

```by
def f(a: f"x{int}"):
    if a == "x5":
        reveal_type(a)  # "x5"
    if a == "zzz":
        reveal_type(a)  # Never
```

## type parameters

a pattern can contain a type parameter:

```by
def render[T](x: T) -> f"a{T}b":
    raise NotImplementedError

reveal_type(render(1))    # "a1b"
reveal_type(render("q"))  # "aqb"
```

## transpilation

python has no template literal types. a pattern becomes `str`, and a fixed set of strings becomes a
`Literal`:

```by
path: f"/{str}"
kind: f"a{1 | 2}b"
```

transpiles to:

```python
path: str
kind: Literal["a1b", "a2b"]
```

converting python back to basedpython does not restore the pattern

for a target before python 3.12:

- the types in a template literal type cannot use the quote of the f-string, as in
    `f"{"get" | "set"}"`. use `f"{'get' | 'set'}"`
- a template literal type in the `{}` of an f-string value, such as the type of a `cast`, is an error
    when one of its strings contains a quote
