# basedpython: `X[*]` shorthand for `Top[X[Any]]`

basedpython provides `X[*]` as sugar for `Top[X[Any]]` — the top materialization of a generic class
parameterized with `Any`. This is useful as a concise way to denote "any specialization of `X`",
particularly for invariant generic classes where the top materialization cannot simplify further.

## list

```by
def _(a: list[*]):
    reveal_type(a)  # revealed: list[*]
```

## dict

```by
def _(a: dict[*, *]):
    reveal_type(a)  # revealed: dict[*, *]
```

## in function signature

```by
def f(x: list[*]) -> set[*]:
    return set()

reveal_type(f)  # revealed: def f(x: list[*]) -> set[*]
```

## in union

```by
def _(a: list[*] | int):
    reveal_type(a)  # revealed: list[*] | int
```

## mixed concrete + star

`*` can be interleaved with concrete type arguments — each `*` is `Any` for its positional typevar:

```by
def _(data: dict[str, *]):
    reveal_type(data)  # revealed: dict[str, *]

def _(data: dict[*, int]):
    reveal_type(data)  # revealed: dict[*, int]
```

## equivalent to explicit Top form

```by
from ty_extensions import Top
from typing import Any

def _(a: list[*], b: Top[list[Any]]):
    reveal_type(a)  # revealed: list[*]
    reveal_type(b)  # revealed: list[*]
```

## in a `.py` file

a `.py` file can't write `X[*]`, but its types display in the same form:

```py
from ty_extensions import Top
from typing import Any

def _(a: Top[list[Any]], b: Top[dict[str, Any]]):
    reveal_type(a)  # revealed: list[*]
    reveal_type(b)  # revealed: dict[str, *]
```

## where the projection can't spell the type

`*` stands for a whole argument, so an argument that only contains a dynamic type keeps the
`Top[...]` form: `list[list[Any]]` would be a different, gradual type

```py
from ty_extensions import Top
from typing import Any

def _(a: Top[list[list[Any]]], b: Top[dict[str, list[Any]]], c: Top[list[int | Any]]):
    reveal_type(a)  # revealed: Top[list[list[Any]]]
    reveal_type(b)  # revealed: Top[dict[str, list[Any]]]
    reveal_type(c)  # revealed: Top[list[int | Any]]
```

a type parameter list has no `*` spelling for a variadic parameter:

```toml
[environment]
python-version = "3.12"
```

```py
from ty_extensions import Top
from typing import Any

class V[*Ts]:
    def m(self, *args: *Ts) -> tuple[*Ts]:
        return args

def _(a: Top[V[*tuple[Any, ...]]], b: V[*tuple[Any, ...]]):
    reveal_type(a)  # revealed: Top[V[*tuple[Any, ...]]]
    reveal_type(b)  # revealed: V[*tuple[Any, ...]]
```

## star nested in union

`*` can appear as one branch of a type-position union. The whole subscript is top-materialized:

```by
def _(a: list[int | *]):
    reveal_type(a[0])  # revealed: object
    a[0] = ""  # error: [invalid-assignment]
    a[0] = 1

def _(a: list[* | int]):
    reveal_type(a[0])  # revealed: object

def _(a: list[int | * | str]):
    reveal_type(a[0])  # revealed: object

def _(a: dict[str, int | *]):
    reveal_type(a["k"])  # revealed: object
```

## tuple

each `*` is one element, read as `Any`, so the tuple keeps its length:

```by
def _(a: tuple[*], b: tuple[int, *], c: tuple[int, *, str]):
    reveal_type(a)  # revealed: (object,)
    reveal_type(b)  # revealed: (int, object)
    reveal_type(c)  # revealed: (int, object, str)

def _(a: tuple[str, str]):
    b: tuple[int, *] = a  # error: [invalid-assignment] "Object of type `(str, str)` is not assignable to `(int, object)`"
```

## type arguments are counted

each `*` is one type argument, so the class's arity applies:

```by
def _(
    a: list[*, *],  # error: [invalid-type-arguments] "Too many type arguments to class `list`: expected 1, got 2"
    b: dict[*],  # error: [invalid-type-arguments] "No type argument provided for required type variable `Value` of class `dict`"
    c: int[*],  # error: [invalid-type-form] "Non-generic class `int` cannot be specialized in a type expression"
): ...
```

## typing aliases

```by
from typing import Dict, List

def _(a: List[*], b: Dict[str, *]):
    reveal_type(a)  # revealed: list[*]
    reveal_type(b)  # revealed: dict[str, *]
```

## variadic type parameters

a `*` beside an unpacked `TypeVarTuple` is one more element:

```by
class C[*Ts]: ...

def _[*Ts](a: C[int, *], b: tuple[*Ts, *]):
    reveal_type(a)  # revealed: C[int, object]
    reveal_type(b)  # revealed: (*: Ts, object)
```

a `*` given to a `ParamSpec` is one positional parameter:

```by
class B[P: (*: *, **: *)]: ...

def _(a: B[*], b: B[int, *]):
    reveal_type(a)  # revealed: B[(object, /)]
    reveal_type(b)  # revealed: B[(int, object, /)]
```

## type

```by
def _(a: type[*]):
    reveal_type(a)  # revealed: type
```

## variable declaration

a variable's annotation reads `*` as a parameter's does. assigning a value of type `Any` reveals the
declared type:

```by
from typing import Any

def _(value: Any):
    x: dict[str, *] = value
    reveal_type(x)  # revealed: dict[str, *]

    y: list[*] = value
    reveal_type(y)  # revealed: list[*]

    z: list[int | *] = value
    reveal_type(z[0])  # revealed: object
```

the declared type is the projection, so a `dict[*, *]` is checked against `dict[str, *]`, not
`dict[str, Any]`:

```by
def _(o: dict[str, int], p: dict[*, *]):
    x: dict[str, *] = o  # ok
    y: dict[*, *] = p  # ok
    z: dict[str, *] = p  # error: [invalid-assignment] "Object of type `dict[*, *]` is not assignable to `dict[str, *]`"
```

a type qualifier keeps its meaning around a projection:

```by
from typing import Any, ClassVar, Final

class A:
    x: ClassVar[list[*]] = []

    def __init__(self, value: Any):
        self.y: dict[str, *] = value

reveal_type(A.x)  # revealed: list[*]
reveal_type(A(1).y)  # revealed: dict[str, *]

def _(value: Any):
    z: Final[dict[str, *]] = value
    reveal_type(z)  # revealed: dict[str, *]
    z = value  # error: [invalid-assignment]
```

## Top and Bottom nested in type position

`ty_extensions.Top` and `Bottom` are normally used as wrappers (`Top[X]`, `Bottom[X]`). basedpython
also accepts them in nested type positions inside a subscript slice, where they trigger
top/bottom-materialization of the enclosing subscript:

```by
from ty_extensions import Top, Bottom

def _(a: list[int | Top]):
    reveal_type(a[0])  # revealed: object
    a[0] = ""  # error: [invalid-assignment]
    a[0] = 1

def _(a: list[int | Bottom]):
    reveal_type(a[0])  # revealed: int
    a[0] = ""  # error: [invalid-assignment]
    a[0] = 1

def _(a: list[Top]):
    reveal_type(a[0])  # revealed: object

def _(a: list[Bottom]):
    reveal_type(a[0])  # revealed: Never

def _(a: dict[str, int | Top]):
    reveal_type(a["k"])  # revealed: object
```

Nested subscripts bind the marker to the innermost enclosing subscript only:

```by
from ty_extensions import Top

def _(a: list[dict[int, Top]]):
    reveal_type(a[0])  # revealed: dict[int, *]
```

Bare `Top` / `Bottom` outside any subscript still errors as today (one argument required).

## `isinstance` narrowing

with `strict-generic-narrowing`, the default under the `strict` preset, an `isinstance` check
against a generic class narrows a value that carries no type arguments for it to the class's
projection:

```toml
[analysis]
strict-generic-narrowing = true
```

```by
class Box[T]:
    def __init__(self, item: T):
        self.item = item

def _(x: object):
    if isinstance(x, list):
        reveal_type(x)  # revealed: list[*]
    if isinstance(x, Box):
        reveal_type(x)  # revealed: Box[*]
```

the narrowed value is the projection, so it is checked against a variable's projection as a
parameter's is:

```by
def _(p: object):
    if isinstance(p, dict):
        x: dict[*, *] = p  # ok
        y: dict[str, *] = p  # error: [invalid-assignment] "Object of type `dict[*, *]` is not assignable to `dict[str, *]`"
```
