# lazy imports

an import in a `.by` file does not run the module until it is first used:

```by
import os

print(os)
```

for python 3.15 and later, this transpiles to a `lazy` import
([PEP 810](https://peps.python.org/pep-0810/)):

```python
lazy import os

print(os)
```

for earlier versions, the output contains helper functions that do the same. see
[before python 3.15](#before-python-315)

the other pages of this documentation show plain imports in transpiled output, for brevity

## which imports are lazy

every `import` and `from … import` at module level is lazy, with these exceptions:

- an import marked [`eager`](#eager-imports)
- `from __future__ import …` and `from x import *`
- an import inside a function, a class body or a `try`
- an import of a module that declares an extension
    [conformance](extensions.md#implicit-imports)
- before python 3.15, [some others](#names-that-are-imported-eagerly)

imports in a `.byi` stub are left as they are

the target version is the `requires-python` of the project, or the `--min-version` of
`by transpile`, `by build` and `by run`

## eager imports

`eager` runs an import where it is written, as python does:

```by
eager from PySide6.QtCore import QObject
eager from __feature__ import snake_case, true_property
```

transpiles to:

```python
from PySide6.QtCore import QObject
from __feature__ import snake_case, true_property
```

use it for a module that has an effect when it is imported, such as registering or patching
something. a lazy import whose names are never used does not run at all

- `eager` does not affect other imports. `__feature__` above only exists after `PySide6` has
    been imported, so both need it
- the names from an `eager` import are never reported as unused
- import sorting ignores `eager`. to keep the order, put a `# isort: split` comment between
    the imports:

```by
eager from PySide6.QtCore import QObject
# isort: split
eager from __feature__ import snake_case, true_property
```

## turning lazy imports off

```toml
[tool.basedpython.lowering]
lazy-imports = false
```

imports then run where they are written. an import marked `lazy` is still lazy:

```by
lazy import csv
```

## before python 3.15

`import os` creates the module object, and runs the module on the first use of an attribute:

```python
os = _lazy_module("os")
```

`from json import dumps` creates nothing. the name is looked up the first time that it is used,
and then stored in the module:

```by
from json import dumps

def show(value: int) -> str:
    return dumps(value)
```

transpiles to:

```python
_by_lazy = _LazyFrom(globals(), ("dumps",))
__getattr__ = _by_lazy.__by_getattr__
__dir__ = _by_lazy.__by_dir__
_lazy_from(_by_lazy, "json", {"dumps": "dumps"})

def show(value: int) -> str:
    return _by_lazy.dumps(value)
```

the definitions of the helpers are left out here

### differences from an ordinary import

other modules can use the name as usual, with `from app import dumps`, `app.dumps`,
`hasattr(app, "dumps")` or `dir(app)`. patching it, as in `mock.patch("app.dumps")`, works too

until the name is used, it is not in the namespace of the module:

| expression                                 | before the first use    |
| ------------------------------------------ | ----------------------- |
| `globals()["dumps"]`, `vars(app)["dumps"]` | `KeyError`              |
| `from app import *`, with no `__all__`     | does not import `dumps` |
| `eval("dumps")` in the module              | `NameError`             |
| `typing.ForwardRef("dumps")`, evaluated    | `NameError`             |

for the same reason, pytest does not collect a test class that a test module imports and does
not use

the value is the one that `json.dumps` has at the first use, and not at the import

### names that are imported eagerly

before python 3.15, these are ordinary imports:

- `import a.b` without an alias. `import a.b as ab` is lazy
- `sys` and `importlib`
- an exception class
- a special form from `typing`, such as `ClassVar`, `Final` or `Protocol`
- a name used in an annotation, other than one on a local variable
- a name used in a decorator
- a name used in a forward reference that the transpiler quotes
- a name that is assigned, deleted or imported again anywhere in the module
- a name that a class body reads, when the body may also define it
- a name used in `f"{dumps=}"` or in a t-string
- a name that starts with two underscores
- every name in a module that has a `from … import *`, or its own `__getattr__` or `__dir__`
- every name in a module compiled with [`by compile`](../cli-reference.md#by-compile)

other names in the same import statement are still lazy
