# keyword-variadic packs

in a `.by` file, `**Kwargs` in a list of type parameters collects named type arguments:

```by
class A[**Kwargs]:
    def get(self) -> (**Kwargs) -> None:
        raise NotImplementedError

def f(a: A[foo=int, bar=str]):
    a.get()(foo=1, bar="x")
```

each named type argument is a *field* of the pack. the order of the fields is significant, so
`A[foo=int, bar=str]` and `A[bar=str, foo=int]` are different types. `A[()]` has no fields

in python, `[**P]` declares a `ParamSpec`. for that, see
[parameter specifications](generics.md#parameter-specifications)

## in a callable type

`**Kwargs` in a [callable type](callable.md) adds the fields as keyword-only parameters:

```by
class A[**Kwargs]:
    def get(self) -> (**Kwargs) -> None: ...
    def with_int(self) -> (int, **Kwargs) -> None: ...

def f(a: A[foo=int, bar=str]):
    reveal_type(a.get())       # (*, foo: int, bar: str) -> None
    reveal_type(a.with_int())  # (int, *, foo: int, bar: str) -> None
```

## inference from keyword arguments

`**kwargs: **Kwargs` takes the fields from the keyword arguments of a call:

```by
class A[**Kwargs]:
    init(**kwargs: **Kwargs)

reveal_type(A(x=1, y="s"))  # final A[x=int, y=str]
reveal_type(A())            # final A[()]
```

the literal types of the arguments are widened: `x=1` gives `int`

pass `**kwargs` to anything that takes the same pack:

```by
def call[**Kwargs](f: (**Kwargs) -> int, **kwargs: **Kwargs) -> int:
    return f(**kwargs)

def area(*, width: int, height: int) -> int:
    return width * height

call(area, width=2, height=3)
call(area, width=2)            # error: `height` is missing
```

## in a dict literal type

`{**Kwargs}` adds the fields to a [dict literal type](typed-dict-literal.md). a field replaces a
key with the same name:

```by
class A[**Kwargs]:
    init(**args: **Kwargs)

    def get(self) -> {"tag": int, **Kwargs}: ...

a = A(a=1, b="s")
reveal_type(a.get())  # {"a": int, "b": str, "tag": int}
```

`protocol(**Kwargs)` adds them to an [inline protocol](inline-protocol.md#keyword-packs)

## with other type parameters

every named type argument is a field of the pack, so the other type arguments have to be given
by position:

```by
class Two[T, **Kwargs]:
    def get(self) -> (T, **Kwargs) -> None: ...

def f(t: Two[bytes, foo=int]):
    reveal_type(t.get())  # (bytes, *, foo: int) -> None
```

## defaults

the default of a pack can only be an earlier pack:

```by
class A[**P, **Q = P]:
    def second(self) -> (**Q) -> None: ...

def f(a: A[foo=int]):
    reveal_type(a.second())  # (*, foo: int) -> None
```

anything else is an error (`invalid-type-variable-default`). every named type argument is a
field of the first pack, so the second one cannot be given separately

## transpilation

a pack is a `ParamSpec` at runtime, and the names of the fields are not kept:

```by
class A[**Kwargs]:
    init(**kwargs: **Kwargs)

def f(a: A[foo=int, bar=str]): ...
```

transpiles to:

```python
class A[**Kwargs]:
    def __init__(self, **kwargs: Kwargs.kwargs): ...

def f(a: A[[int, str]]): ...
```

`by transpile --reverse` turns a python `[**P]` into `[P: (...)]`

## limitations

- a pack cannot be passed on as a type argument, as in `A[**Kwargs]`
- in a class with a pack, the literal types of the other type parameters are not widened:
    `Two(1, a=1)` gives `Two[1, a=int]`
- `**P` in a `.byi` or `.pyi` stub is a `ParamSpec`

## see also

- [bounds on a variadic pack](pack-bounds.md): `**Kwargs: int` and `**Kwargs: **{"a": int}`
- [keyword arguments in subscripts](kw-subscript.md): type arguments by name
