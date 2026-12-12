# eager imports

an import in a `.by` file is deferred until a name it binds is first used. `eager` runs it where it
is written instead, as python runs one.

## an eager import binds what an import binds

```by
eager import os
eager from collections import OrderedDict as Ordered

reveal_type(os.sep)  # revealed: LiteralString
reveal_type(Ordered)  # revealed: <class 'OrderedDict'>
```

## `eager` is still a name

`eager` is a keyword only ahead of `import` or `from`.

```by
eager = 1
reveal_type(eager)  # revealed: 1
```

## an import that is never deferred

an import inside a function, a class body or a `try`, a star import and a `__future__` import always
run where they are written, so `eager` changes nothing there, and is accepted.

```by
eager from __future__ import annotations  # ok
eager from os import *  # ok

def f():
    eager import os  # ok

class C:
    eager from typing import Any  # ok

try:
    eager import json  # ok
except ImportError:
    pass
```

## `eager` in a python file

```py
# error: [invalid-syntax] "`eager` imports are not valid in `.py` files"
eager import os
```
