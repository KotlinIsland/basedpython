# typeof

`typeof` followed by an expression is the type of the expression:

```by
let config = {"port": 1}

def f(x: typeof config) -> typeof config:
    return x

g: typeof config | None = None
```

transpiles to:

```python
from typing import Final
from ty_extensions import TypeOf

config: Final = {"port": 1}

def f(x: TypeOf[config]) -> TypeOf[config]:
    return x

g: TypeOf[config] | None = None
```

it is the narrowed type at that point, so after `b: int = 1` the type `typeof b` is `1`

`typeof` is only a keyword when an expression comes after it, so `typeof = 5` still works. it cannot be used in `.py`
files
