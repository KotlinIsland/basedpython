# decorating anything

a decorator can be written in a type, and above an annotated variable. it adds metadata to the
type, as `typing.Annotated` does:

```by
let b: @meta int = 1

@Field(gt=0)
age: int = 1
```

transpiles to:

```python
from typing import Annotated, Final

b: Final[Annotated[int, meta]] = 1

age: Annotated[int, Field(gt=0)] = 1
```

the type itself does not change: `Annotated[int, meta]` and `int` are assignable to each other

a decorator is an ordinary expression, evaluated where it is written

## on a type

a decorator can be used wherever a type can, including inside another type:

| basedpython            | python output                     |
| ---------------------- | --------------------------------- |
| `@meta int`            | `Annotated[int, meta]`            |
| `@field(gt=0) int`     | `Annotated[int, field(gt=0)]`     |
| `list[@meta int]`      | `list[Annotated[int, meta]]`      |
| `def f() -> @meta int` | `def f() -> Annotated[int, meta]` |

### precedence

a decorator applies to everything after it, including the whole of a union:

```by
a: @meta int | None
```

transpiles to:

```python
a: Annotated[int | None, meta]
```

`@meta int?` decorates the optional in the same way. a
[use-site type modifier](type-modifiers.md) applies only to the operand after it

use parentheses to decorate one member of a union:

```by
a: (@meta int) | str
```

transpiles to:

```python
a: Annotated[int, meta] | str
```

the decorator can be a name, an attribute, a call or a subscript. parentheses after it are the
arguments of a call when a type comes after them, and the decorated type otherwise:

| basedpython           | reads as                        |
| --------------------- | ------------------------------- |
| `@meta (int \| None)` | `meta` decorating `int \| None` |
| `@field (gt=0) int`   | `field(gt=0)` decorating `int`  |
| `@meta() int`         | `meta()` decorating `int`       |

### more than one

several decorators make one `Annotated`, with the innermost decorator first:

```by
a: @x @y int
```

transpiles to:

```python
a: Annotated[int, y, x]
```

## above a variable

a decorator above a variable decorates the variable's whole type:

| basedpython               | transpiled python                 |
| ------------------------- | --------------------------------- |
| `@foo` + `x: int = 1`     | `x: Annotated[int, foo] = 1`      |
| `@foo` + `var x: int = 1` | `x: Annotated[int, foo] = 1`      |
| `@foo` + `let a: T = 1`   | `a: Final[Annotated[T, foo]] = 1` |

several decorators are ordered as they are in a type:

```by
@outer
@inner
x: int = 1
```

transpiles to:

```python
x: Annotated[int, inner, outer] = 1
```

the variable needs both an annotation and a value. otherwise it is a syntax error:

```by
@foo
x = 1        # error: the binding needs a type

@foo
let a: int   # error: a declaration with no value
```

so is a decorator above any other statement:

```by
@foo
if ready:    # error: Expected a definition or a binding after decorator
    run()
```
