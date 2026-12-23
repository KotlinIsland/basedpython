# implicit overloads

two or more functions without a body and with the same name are overloads. the function with the
body follows them:

```by
def parse(s: str) -> int
def parse(s: bytes) -> int
def parse(s):
    return int(s)
```

transpiles to:

```python
from typing import overload

@overload
def parse(s: str) -> int: ...
@overload
def parse(s: bytes) -> int: ...
def parse(s):
    return int(s)
```

this works in modules, classes and functions. the function with the body can have
[modifiers](modifiers.md), such as `final def`

a single function without a body is an error (`missing-function-body`)
