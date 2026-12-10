# basedpython: `or` / `and` type operators

basedpython accepts the keywords `or` and `and` in type positions as spellings of union and
intersection — `A or B` is `A | B`, `A and B` is `A & B`.

```toml
[environment]
python-version = "3.12"
```

## `or` is union

```by
def f(x: int or str) -> None:
    reveal_type(x)  # revealed: int | str
```

## `and` is intersection

```by
class P: ...
class Q: ...

def f(x: P and Q) -> None:
    reveal_type(x)  # revealed: P & Q
```

## n-ary chains flatten

```by
class A: ...
class B: ...
class C: ...

def f(x: A and B and C, y: int or str or None) -> None:
    reveal_type(x)  # revealed: A & B & C
    reveal_type(y)  # revealed: int | str | None
```

## `and` binds tighter than `or`

matching python's boolean precedence, and `&` over `|`:

```by
class A: ...
class B: ...
class C: ...

def f(x: A and B or C) -> None:
    reveal_type(x)  # revealed: (A & B) | C
```

## parentheses compose

```by
class A: ...
class B: ...
class C: ...

def f(x: (A or B) and C) -> None:
    reveal_type(x)  # revealed: (A & C) | (B & C)
```

## keyword and symbolic forms mix

```by
class A: ...
class B: ...
class C: ...

def f(x: A & B and C, y: int | str or None) -> None:
    reveal_type(x)  # revealed: A & B & C
    reveal_type(y)  # revealed: int | str | None
```

## nested in a generic

```by
class HasA:
    a: int

class HasB:
    b: str

def f(items: list[HasA and HasB], names: list[int or str]) -> None:
    if items and names:
        reveal_type(items[0].a)  # revealed: int
        reveal_type(items[0].b)  # revealed: str
        reveal_type(names[0])  # revealed: int | str
```

## every operand is checked

a union or intersection evaluates all of its operands, so an operand that `1 or ...` or
`None and ...` would skip as a value is still checked, wherever the operation is read as a type:

```by
from typing import cast

a: 1 or Undefined  # error: [unresolved-reference]
b: None and Missing  # error: [unresolved-reference]
c = cast(1 or Absent, 1)  # error: [unresolved-reference]
d = list[0 or Gone]()  # error: [unresolved-reference]
```

and a name an operand reads resolves to its binding there:

```by
from typing import TypeAlias, cast
from typing_extensions import TypeForm

class A: ...

x = cast(1 or A, 1)
reveal_type(x)  # revealed: 1 | A

type X = 1 or A

def f(v: X) -> None:
    reveal_type(v)  # revealed: 1 | A

def g[T](form: TypeForm[T]) -> T:
    raise ValueError

reveal_type(g(1 or A))  # revealed: 1 | A

Y: TypeAlias = 1 or Absent  # error: [unresolved-reference]
```

## a `TypeForm` argument

a call infers an argument as a value before reading it as a type for a `TypeForm` parameter, and an
operand the value skips is resolved again once the argument is read as a type

`shapes.by`:

```by
class Square: ...
```

`main.by`:

```by
import shapes
from typing_extensions import TypeForm

def g[T](form: TypeForm[T]) -> T:
    raise ValueError

reveal_type(g(1 or shapes.Square))  # revealed: 1 | Square
g(1 or shapes.Square)
g(1 or shapes.Circle)  # error: [missing-attribute]
```

## intersection of attribute presence

```by
class HasA:
    a: int

class HasB:
    b: str

def f(x: HasA and HasB) -> tuple[int, str]:
    return (x.a, x.b)
```

## value positions keep boolean semantics

`or` / `and` outside type positions are ordinary boolean operators:

```by
def f(a: int, b: int) -> None:
    reveal_type(bool(a) or bool(b))  # revealed: bool
    x = True and False
    reveal_type(x)  # revealed: False
```

a value short-circuits, so the operand it skips is never evaluated:

```by
y = 1 or undefined_name  # ok
```

and a variable holding the value is not a type:

```by
Z = 1 or 2

def f(p: Z): ...  # error: [invalid-type-form] "Variable of type `1` is not allowed in a parameter annotation"
```

## still rejected in python files

```py
def f(
    x: int or str,  # error: [invalid-type-form] "Boolean operations are not allowed in parameter annotations"
    y: int and str,  # error: [invalid-type-form] "Boolean operations are not allowed in parameter annotations"
) -> None: ...
```
