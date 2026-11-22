# Modules a wheel installs differently

A project packaged with `basedpython.build` is installed from a wheel, which holds the packages of
its packaging roots (the module roots it declares, or the project root where it declares none), and
the namespace packages it declares there, in one directory among the installed packages. Python
searches that directory after `PYTHONPATH` and the standard library, and finds no module the wheel
does not ship. Where python, importing the installed wheel, takes a name for another module than
`by check` resolves it to, or finds nothing of a module a shipped module imports, the name is
reported.

## A module a shipped package imports from outside a package

A module at the top of a packaging root is no package, and the wheel ships it not at all.

```toml
[environment]
root = ["src", "lib"]
```

`pyproject.toml`:

```text
[build-system]
build-backend = "basedpython.build"
```

`lib/helpers.by`:

```by
X: int = 1
```

`src/app/__init__.by`:

```by
import helpers  # error: [unshippable-first-party-module]
```

## An import only a type checker runs

An import in `if TYPE_CHECKING:`, or in a clause after one of `not TYPE_CHECKING`, never runs in the
installed program, so a module it names need not be shipped.

```toml
[environment]
root = ["src", "lib"]
```

`pyproject.toml`:

```text
[build-system]
build-backend = "basedpython.build"
```

`lib/helpers.by`:

```by
X: int = 1
```

`src/app/__init__.by`:

```by
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    import helpers  # no diagnostic

if not TYPE_CHECKING:
    pass
else:
    from helpers import X  # no diagnostic
```

## A module of the project root

With `src` declared, the project root is no packaging root: what is in it is the project's tests and
scripts, which the wheel does not ship.

```toml
[environment]
root = ["src", "."]
```

`pyproject.toml`:

```text
[build-system]
build-backend = "basedpython.build"
```

`config.by`:

```by
DEBUG: bool = False
```

`src/app/__init__.by`:

```by
from config import DEBUG  # error: [unshippable-first-party-module]
```

## A package two packaging roots provide

The wheel installs both into one directory, where their initializers are one file, while `by check`
reads the package of the root it searches first. The name is reported in the initializer of the
other.

```toml
[environment]
root = ["src", "lib"]
```

`pyproject.toml`:

```text
[build-system]
build-backend = "basedpython.build"
```

`src/common/__init__.py`:

```py
name = "src"
```

`lib/common/__init__.py`:

```py
name = 1  # error: [unshippable-first-party-module]
```

## A package named as a module of the standard library

Python imports the standard library's module before the installed wheel's package of its name.

```toml
[environment]
root = ["src"]
```

`pyproject.toml`:

```text
[build-system]
build-backend = "basedpython.build"
```

`src/json/__init__.py`:

```py
x = 1  # error: [unshippable-first-party-module]
```

## A package named as a module of a newer standard library

A wheel installs on every version of python from the one checked for, so a package is reported where
the standard library of any of them has a module of its name: `tomllib` is one from python 3.11.

```toml
[environment]
root = ["src"]
python-version = "3.10"
```

`pyproject.toml`:

```text
[build-system]
build-backend = "basedpython.build"
```

`src/tomllib/__init__.py`:

```py
# snapshot: unshippable-first-party-module
def loads(text: str) -> dict[str, object]:
    return {}
```

```snapshot
error[unshippable-first-party-module]: Module `tomllib` resolves to another module once the project is installed from its wheel
 --> src/src/tomllib/__init__.py:2:1
  |
2 | def loads(text: str) -> dict[str, object]:
  | ^
info: `by check` resolves `tomllib` to `/src/src/tomllib/__init__.py`
info: once a wheel of the project is installed, python imports the standard library's module `tomllib`, which python 3.11 and later have, ahead of the installed packages
info: a wheel installs the packages of the project's packaging roots, and the namespace packages it declares there, into one directory among the installed packages, which python searches after `PYTHONPATH` and the standard library, and ships no module outside a package, and in each directory python imports a package before a module of one name and a module before a namespace package, and never reads a stub
```

## Modules the wheel ships

A shipped module importing another one the wheel ships, and a module at the top of a packaging root
nothing shipped imports, are not reported.

```toml
[environment]
root = ["src"]
```

`pyproject.toml`:

```text
[build-system]
build-backend = "basedpython.build"
```

`src/app/__init__.by`:

```by
from app.util import shout  # no diagnostic
```

`src/app/util.by`:

```by
def shout(s: str) -> str:
    return s.upper()
```

`src/cli.by`:

```by
from app import shout  # no diagnostic
```

## A namespace package the project declares

The wheel ships a namespace package the project declares at the top of a packaging root as a
directory without an initializer, which python imports as one.

```toml
[environment]
root = ["src"]
namespace-packages = ["src/acme"]
```

`pyproject.toml`:

```text
[build-system]
build-backend = "basedpython.build"
```

`src/acme/thing.by`:

```by
T: int = 1
```

`src/app/__init__.by`:

```by
import acme.thing  # no diagnostic
```

## A namespace package the project does not declare

A directory holding only python is a namespace package to python, as a directory of tests or scripts
is, and the wheel ships it only where the project declares it.

```toml
[environment]
root = ["src"]
```

`pyproject.toml`:

```text
[build-system]
build-backend = "basedpython.build"
```

`src/tools/run.py`:

```py
R = 1
```

`src/app/__init__.by`:

```by
import tools.run  # error: [unshippable-first-party-module]
```

## A namespace package another root has a directory of

The wheel ships a namespace package from the root whose directory is declared. A directory of its
name in another root is shipped where it is declared too, and a module in one that is not is none of
the wheel's, though it is a module of the namespace package to the project.

```toml
[environment]
root = ["src", "lib"]
package-roots = ["src", "lib"]
namespace-packages = ["src/acme"]
```

`pyproject.toml`:

```text
[build-system]
build-backend = "basedpython.build"
```

`src/acme/one.by`:

```by
ONE: int = 1
```

`lib/acme/two.py`:

```py
TWO = 2
```

`src/app/__init__.by`:

```by
import acme.one  # no diagnostic
import acme.two  # error: [unshippable-first-party-module]
```

## A project basedpython does not package

Without `basedpython.build` as its build backend, a project is not packaged by basedpython, and
nothing is asked of a wheel.

```toml
[environment]
root = ["src", "lib"]
```

`lib/helpers.by`:

```by
X: int = 1
```

`src/app/__init__.by`:

```by
import helpers  # no diagnostic
```
