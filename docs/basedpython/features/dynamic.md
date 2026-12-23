# dynamic

`dynamic` is `typing.Any`, and needs no import:

```by
x: dynamic
def f(x: dynamic) -> dynamic: ...
xs: list[dynamic]
```

transpiles to:

```python
from typing import Any

x: Any
def f(x: Any) -> Any: ...
xs: list[Any]
```

it can be used inside any other type:

| basedpython                    | transpiled python      |
| ------------------------------ | ---------------------- |
| `dynamic`                      | `Any`                  |
| `dynamic \| None`              | `Any \| None`          |
| `dict[str, dynamic]`           | `dict[str, Any]`       |
| `Callable[[dynamic], dynamic]` | `Callable[[Any], Any]` |
| `Annotated[dynamic, meta]`     | `Annotated[Any, meta]` |

## scope

`dynamic` only has this meaning in a type. as a value it is an ordinary name, so
`dynamic = 5` is allowed. if the module defines something named `dynamic`, a type
uses that definition instead

## converting from python

`by transpile --reverse` rewrites `Any` to `dynamic` in annotations, when the name is
`typing.Any`
