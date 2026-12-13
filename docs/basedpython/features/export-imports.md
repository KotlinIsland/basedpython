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

the list is the module's `__all__`, which is what `from m import *` binds and what a type
checker reads as the module's public api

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
    function or class binds it through a `global`. a stub exports it, since a stub's reader takes
    the declaration for the definition
- a `let` or `var` inside a compound statement, which is scoped to its block

`public` spells the default, so `public def f()` is exported exactly as `def f()` is

## a name the module may not bind

`from m import *` raises `AttributeError` for a name `__all__` lists that `m` does not have, so
the list written down ahead of time only holds names the module has bound once it has run,
whatever platform and python version it runs on. a name is one of those when a statement of the
module body itself binds it, and nothing in the module deletes it:

- the statement is not an `if`, `try`, `for`, `while`, `with` or `match`, nor a `let` with an
    `else`, nor inside one
- the statement always binds the name once it completes, which a walrus does not, since the
    expression around it may never evaluate it, and neither does `except ... as name`, whose name
    python deletes again
- no `del` deletes the name, neither in the module body nor in a function or class that declares
    it `global`, nor in a [trailing block](trailing-lambdas.md) that assigns it, which writes the
    module's name

every other name is added to `__all__` as the module runs, if it is bound by then:

```by
import sys

if sys.platform == "win32":
    SEP = "\\"
else:
    SEP = "/"

def join(*parts: str) -> str:
    return SEP.join(parts)
```

ends with:

```python
__all__ = ["join"]
__all__ += _by_exported_names(__all__, ("SEP",))
```

## star exports

`from x export *` binds what `from x import *` binds, and re-exports each of those names:

```by
from .shapes export *
```

transpiles to:

```python
from .shapes import *; _by_star_export("__by_star_exports__", "shapes", 1, ("Circle",))
__all__ = []
__all__ += _by_exported_names(__all__, (), "__by_star_exports__")
```

with `.shapes` defining a `class Circle`

which names those are is python's answer for `x`: the names its `__all__` lists, or with no
`__all__` every name it binds that does not start with `_`. the module `x` the running program
imports gives that answer, so each star export records what it bound as it runs, and the names
are added once the module has run. a star export that never ran, one in a `try` whose module is
missing, or under an `if` that was false, re-exports nothing

a plain `from x import *` binds the same names, and exports none of them

## a hand-written `__all__`

a module that binds `__all__` itself is given no other: its own list is what it exports. that
is a module-level binding, or one in a function or class that declares `__all__` `global`

```by
def api(): ...
def helper(): ...

__all__ = ["api"]
```

listing a `private` name in it is `private-export`

## stubs

a stub never runs, so its `__all__` lists every name up front, in one list, with each name a
star export re-exports as the checker reads it. a stub with a star export of a module the checker
can't find, which it reports as `import-not-found`, is given no `__all__`, so that its star import
re-exports whatever that module has

a star import in a `.pyi` re-exports what it binds, so `by transpile --reverse` writes one as
`from x export *` in the `.byi` it produces

## from python

a star import of a python module with no `__all__` binds what the module's own star imports
bound, so `by transpile --reverse` writes each of them as `from x export *`. a module with an
`__all__` of its own keeps its star imports as they are

python's star import of such a module binds each module it imports too, which a basedpython
module does not export, so the `.by` re-exports only the imports the python spelled as
re-exports, `import x as x` and `from x import y as y`

## `export` is not a declaration modifier

every name a module binds is exported unless it is `private`, so there is nothing for an
`export` ahead of a declaration to mark. writing one is a syntax error:

```by
export def api(): ...  # error: `export` is not a declaration modifier
```

drop it, or write `public`

## export imports

`from x export y` is the re-exporting form of `from x import y`

```by
from collections.abc import Sequence
from .models export Widget
```

transpiles to:

```python
from collections.abc import Sequence
from .models import Widget as Widget
```

`name as name` is python's explicit re-export convention: it marks the binding
as deliberately part of the importing module's public api rather than an
implementation detail it happens to need. `export` says the same thing without
writing the name twice

### why it matters

in a stub file a plain `import` is private. importing through it is an error,
while an exported name is visible to the outside:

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

the same distinction drives ruff's unused-import rule (`F401`): an exported
name is never reported as unused, because nothing local is meant to reference
it

### restrictions

`export` binds each name under itself, so `from x export a as b` has no
meaning and is a parse error: a rename binds a *different* name — use
`import … as …`

a relative import may omit its module, so `from . export y` is a module-less
relative export. write `from . export import y` (or `from .export import y`) to
import from a module actually named `export`

### reverse transform

`by reverse` rewrites the python spelling back:

```python
from x import a as a, b as b
```

becomes

```by
from x export a, b
```

it only fires when *every* alias in the statement is a redundant alias. a mixed
statement (`from x import a as a, b`) has no single-keyword form, so it is left
as written

## related

- [modifiers and visibility](modifiers.md) — `public`, and the `private` modifier that keeps a
    name out of the module's exports
- [lazy imports](lazy-imports.md) — `lazy from x export y` composes as expected
