# module exports

a module exports every module-level name it binds itself, other than a `private` one or one
that starts with `_`. a name it only imports is not exported, and `from x export y` re-exports
one

```by
import json
from .models export Widget

def load(path: str) -> Widget: ...

private def parse(text: str) -> Widget: ...
```

transpiles to:

```python
import json
from .models import Widget as Widget

def load(path: str) -> Widget: ...

def _parse(text: str) -> Widget: ...
__all__ = ["Widget", "load"]
```

`__all__` decides what `from m import *` binds, and tells a type checker what the module's
public api is

## what a module exports

each module-level name the module binds itself is exported: a `def`, a `class`, a `type`
alias, a `sentinel`, an assignment or a `let`/`var` declaration, a `for`, `with` or `match`
target, a walrus, and a name a function or class declares `global` and binds.
so is a name it re-exports: `from x export y`, and python's spellings of a re-export,
`from x import y as y` and `import x as x`

these are not exported:

- a `private` name, which is renamed with a leading underscore (see
    [modifiers and visibility](modifiers.md#private-and-protected))
- a name that starts with `_`
- a name the module only imports: `import x`, `from x import y`, `from x import y as z`, and
    every name a plain `from x import *` binds
- a name the module only declares, `x: int` with no value, which is never bound, unless a
    function or class binds it through a `global`. a stub does export it
- a `let` or `var` inside a compound statement, which is scoped to its block

`public def f()` is the same as `def f()`

## names that are not always bound

a name that may not exist once the module has run is added to `__all__` as the module runs, if it
is bound by then. this is a name that is only bound inside an `if`, `try`, `for`, `while`, `with` or
`match`, by a walrus or a `let` with an `else`, or that is deleted somewhere with `del`:

```by
import sys

if sys.platform == "win32":
    SEP = "\\"
else:
    SEP = "/"

def join(*parts: str) -> str:
    return SEP.join(parts)
```

transpiles to a module that ends with:

```python
__all__ = ["join"]
__all__ += _by_exported_names(__all__, ("SEP",))
```

## star exports

`from x export *` binds the names that `from x import *` binds, and re-exports them:

```by
from .shapes export *
```

transpiles to:

```python
from .shapes import *; _by_star_export("__by_star_exports__", "shapes", 1, ("Circle",))
__all__ = []
__all__ += _by_exported_names(__all__, (), "__by_star_exports__")
```

where `.shapes` defines a `class Circle`

these are the names in the `__all__` of `x`, or without one, every name it binds that does not start
with `_`. they are read when the program runs. a star export that did not run, such as one under an
`if` that was false, re-exports nothing

a plain `from x import *` binds the same names and exports none of them

## a hand-written `__all__`

a module that assigns `__all__` itself exports what is in its own list:

```by
def api(): ...
def helper(): ...

__all__ = ["api"]
```

a `private` name in the list is an error (`private-export`)

## stubs

the `__all__` of a stub lists every name, including the ones from star exports. a stub with a star
export of a module that cannot be found (`import-not-found`) gets no `__all__`

## from python

`by transpile --reverse` rewrites python's re-exports:

- `from x import a as a, b as b` becomes `from x export a, b`. a statement that also imports a name
    without re-exporting it is left as it is
- `from x import *` becomes `from x export *`, in a stub and in a module without an `__all__`

a python module without an `__all__` also exports the names it imports, and a basedpython module does
not. so `from m import *` can bind fewer names after `m` is converted

## `export` is not a declaration modifier

`export` before a definition is a syntax error, because module-level names are exported by default:

```by
export def api(): ...  # error: `export` is not a declaration modifier
```

## export imports

`from x export y` imports `y` and re-exports it:

```by
from collections.abc import Sequence
from .models export Widget
```

transpiles to:

```python
from collections.abc import Sequence
from .models import Widget as Widget
```

### in stubs

a name that a stub only imports cannot be imported from it:

```by
# lib.byi
from typing import Any        # private to the stub
from .impl export Widget      # part of lib's api
```

```by
# main.by
from lib import Widget        # ok
from lib import Any           # error: module `lib` has no member `Any`
```

a re-exported name is not reported as an unused import

### restrictions

`from x export a as b` is a syntax error

`from . export y` re-exports `y` from the package. to import from a module named `export`, write
`from .export import y`

## related

- [modifiers and visibility](modifiers.md): `public`, and the `private` modifier that keeps a
    name out of the module's exports
- [lazy imports](lazy-imports.md): `lazy from x export y` is a lazy re-export
