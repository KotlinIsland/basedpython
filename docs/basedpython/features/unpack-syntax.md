# unpack syntax

`*T` in a type can be used for a target before python 3.11, where python does not support it:

```by
def f(*args: *(int, *: str)):
    pass
```

transpiles to:

```python
from typing_extensions import Unpack
def f(*args: Unpack[tuple[int, Unpack[tuple[str, ...]]]]):
    pass
```

it works for the annotation of `*args`, and in a subscript:

```by
def f(coords: tuple[*Ts]): ...

class Stack(Generic[*Ts]): ...
```

unpacking a value, as in `[*xs]` or `f(*xs)`, is not changed. for python 3.11 and above the output keeps the `*`
