# `some` parameters

`some T` in the annotation of a parameter gives the parameter its own type parameter, with the
upper bound `T`. the rest of the signature can use that type by the name of the parameter:

```by
def echo(s: some str) -> s:
    return s

echo("hi")  # "hi"
```

transpiles to:

```python
from typing import TypeVar
_s = TypeVar("_s", bound=str)
def echo(s: _s) -> _s:
    return s
```

`echo` accepts any `str`, and returns the type it is called with, such as a literal or a subclass
of `str`. it is a shorter way to write `def echo[S: str](s: S) -> S`

each `some` parameter has its own type:

```by
def pair(a: some int, b: some str) -> tuple[a, b]:
    return (a, b)

pair(1, "x")  # (1, "x")
```

an argument that does not match the bound is an error (`invalid-argument-type`)

## where it can be used

- the bound can be any type, such as a union or an optional: `n: some int?`
- `some` can only be written at the start of a parameter's annotation. `list[some int]`, a return
    type and the annotation of a variable are syntax errors
- it cannot be used on `*args` or `**kwargs`. use a type parameter instead:
    `def first[T: int](*xs: T) -> T`
- in the body of the function the name is the parameter, as usual. it is only a type in the
    signature

the output always uses a `TypeVar`, including for targets that have type parameter syntax

## in inferred signatures

the inferred type of an unannotated parameter is shown with `some` too. see
[sound types](sound-types.md):

```by
def twice(n = 1):
    return n * 2

reveal_type(twice)  # def twice(n: some int = 1) -> n * 2
```

see also [generics](generics.md)
