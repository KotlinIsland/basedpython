# Modules the build lays out differently

`by build`, `by run` and `by compile` lay every module root inside the project out in one directory,
and a file below no root relative to the project root, and python imports from that directory before
`PYTHONPATH`, the standard library and the installed packages. In it, python imports a package
before a module of one name and a module before a namespace package, and never reads a stub.
`by check` instead searches the extra search paths and then the first-party roots, in order, and
takes the first module or package it finds.

Where the two take a module name for different modules, a program `by check` passes would run other
code than the code it checked, and where python finds nothing of a module `by check` resolves, the
program would fail to import it, so the name is reported: in the module python imports instead,
where that is a source of the project, or else in the module `by check` resolves the name to. They
agree where they take the same module, or where `by check` reads a stub of the kind of module python
imports, which is what a stub is for.

## A module and a package of one name

The roots are searched in the order `environment.root` lists them, so `by check` takes `config` from
`lib`, while python would import the package.

```toml
[environment]
root = ["lib", "."]
```

`lib/config.by`:

```by
debug = False
```

`config/__init__.by`:

```by
# snapshot: shadowed-first-party-module
debug = True
```

```snapshot
error[shadowed-first-party-module]: Module `config` resolves to another module once the project is built
 --> src/config/__init__.by:2:1
  |
2 | debug = True
  | ^
info: `by check` resolves `config` to `/src/lib/config.by`
info: once `by build` or `by run` lays the project out, python imports `config` from `/src/config/__init__.by`
info: the build lays the project's module roots out in one directory, which python searches before `PYTHONPATH`, the standard library and the installed packages, and in each directory it imports a package before a module of one name and a module before a namespace package, and never reads a stub
```

`main.by`:

```by
from config import debug

reveal_type(debug)  # revealed: False
```

## Two packages of one name

Python makes one package of the two, holding the modules of both, while `by check` takes the package
from the first root.

```toml
[environment]
root = ["lib", "."]
```

`lib/common/__init__.py`:

```py
name = "lib"
```

`common/__init__.py`:

```py
name = 1  # error: [shadowed-first-party-module]
```

`main.py`:

```py
import common

reveal_type(common.name)  # revealed: Literal["lib"]
```

## A module three roots provide

Python imports the package before either module, in the one directory, while `by check` takes the
module of `lib`. The module of `vendor` is neither, and is not reported; the build refuses it beside
the module of `lib` as two files it lays out at one path.

```toml
[environment]
root = ["lib", "vendor", "."]
```

`lib/config.py`:

```py
debug = False
```

`vendor/config.py`:

```py
debug = 1  # no diagnostic
```

`config/__init__.py`:

```py
# snapshot: shadowed-first-party-module
debug = "package"
```

```snapshot
error[shadowed-first-party-module]: Module `config` resolves to another module once the project is built
 --> src/config/__init__.py:2:1
  |
2 | debug = "package"
  | ^
info: `by check` resolves `config` to `/src/lib/config.py`
info: once `by build` or `by run` lays the project out, python imports `config` from `/src/config/__init__.py`
info: the build lays the project's module roots out in one directory, which python searches before `PYTHONPATH`, the standard library and the installed packages, and in each directory it imports a package before a module of one name and a module before a namespace package, and never reads a stub
```

## A package without an initializer

A directory holding a basedpython module below a package root is a package, which the build gives an
initializer, so python imports it before a module of its name. The build writes the initializer, so
the name is reported in the module `by check` resolves it to.

```toml
[environment]
root = ["lib", "."]
```

`lib/util.by`:

```by
x = 1  # error: [shadowed-first-party-module]
```

`util/a.by`:

```by
y = 1  # no diagnostic
```

`util/b.by`:

```by
z = 1
```

## A package without an initializer, with a stub for one

A stub for the initializer of such a directory describes the package, and the build still gives the
directory the initializer python imports, so python imports the package all the same.

```toml
[environment]
root = [".", "src"]
package-roots = ["src"]
```

`util.by`:

```by
x = 1  # error: [shadowed-first-party-module]
```

`src/util/__init__.byi`:

```byi
y: int  # no diagnostic
```

`src/util/a.by`:

```by
y = 1  # no diagnostic
```

## A package without an initializer, searched first

Where `by check` resolves the name to such a package, it takes the package python imports, and the
module of the name beside it is read by neither.

```toml
[environment]
root = ["src", "."]
package-roots = ["src"]
```

`src/util/a.by`:

```by
y = 1  # no diagnostic
```

`util.by`:

```by
x = 1  # no diagnostic
```

`main.by`:

```by
import util.a  # no diagnostic
```

## A package without an initializer, with a compiled one

`by check` cannot read a compiled initializer, so it reads the directory as a package without an
initializer, the package python imports through the compiled one, before the module of the name
beside it.

```toml
[environment]
root = ["src", "lib"]
package-roots = ["src"]
```

`src/util/__init__.cpython-313-darwin.so`:

```text
```

`src/util/a.by`:

```by
y = 1  # no diagnostic
```

`lib/util.py`:

```py
x = 1  # no diagnostic
```

`main.by`:

```by
import util.a  # no diagnostic
```

## Portions of a namespace package

Directories of one name without an initializer are portions of a namespace package, which python and
`by check` both assemble from every portion there is.

```toml
[environment]
root = ["lib", "."]
```

`lib/ns/a.py`:

```py
```

`ns/b.py`:

```py
```

`main.py`:

```py
import ns.a  # no diagnostic
import ns.b  # no diagnostic
```

## A name inside portions of a namespace package

Python searches every portion for a name inside a namespace package, as it searches the module roots
for a name at the top, so a module and a package of one name inside portions are reported.

```toml
[environment]
root = ["lib", "."]
```

`lib/ns/a.py`:

```py
x = 1
```

`ns/a/__init__.py`:

```py
y = 1  # error: [shadowed-first-party-module]
```

## An extra search path

`by check` searches an extra search path before the first-party roots, while python never searches
one outside the project, which `by build` and `by run` do not lay out: of the names `util`, python
imports the package of the project.

```toml
[environment]
extra-paths = ["/vendor"]
```

`/vendor/util.py`:

```py
x = 1
```

`util/__init__.py`:

```py
y = 1  # error: [shadowed-first-party-module]
```

`main.py`:

```py
import util

reveal_type(util.x)  # revealed: Literal[1]
```

## A module only an extra search path outside the project provides

A name only one directory provides is asked about all the same: python never searches an extra
search path outside the project, so of a module there it finds nothing, and of a namespace package
there, nothing of the modules inside it.

```toml
[environment]
extra-paths = ["/vendor"]
```

`/vendor/helpers.py`:

```py
x = 1  # error: [shadowed-first-party-module]
```

`/vendor/tools/lint.py`:

```py
y = 1  # error: [shadowed-first-party-module]
```

`main.py`:

```py
import helpers  # no diagnostic
import tools.lint  # no diagnostic
```

## An editable install inside the project

An editable install of a directory of the project is laid out as a module root of its own, though
`by check` searches it only after the first-party roots and the installed packages. Here `by check`
takes `utils` from `src`, while python imports the package of the editable install before the module
of its name.

```toml
[environment]
root = ["src"]
python = "/.venv"
```

`/.venv/pyvenv.cfg`:

```cfg
home = /do/re/mi//cpython-3.13.2-macos-aarch64-none/bin
```

`/do/re/mi//cpython-3.13.2-macos-aarch64-none/bin/python`:

```text
```

`/.venv/<path-to-site-packages>/core.pth`:

```pth
/src/packages/core/src
```

`src/utils.py`:

```py
v = "module"
```

`packages/core/src/utils/__init__.py`:

```py
v = 1  # error: [shadowed-first-party-module]
```

`src/main.py`:

```py
import utils

reveal_type(utils.v)  # revealed: Literal["module"]
```

## A name inside a namespace package of the installed packages

A namespace package can have portions in the installed packages and in the tree. `by check` never
searches the project root unless it is a root, so here it takes `acme.util` from the installed
packages, while python searches the portion the build lays out from the project root first, and
imports the project's `acme/util.py`.

```toml
[environment]
root = ["src"]
python = "/.venv"
```

`/.venv/pyvenv.cfg`:

```cfg
home = /do/re/mi//cpython-3.13.2-macos-aarch64-none/bin
```

`/do/re/mi//cpython-3.13.2-macos-aarch64-none/bin/python`:

```text
```

`/.venv/<path-to-site-packages>/acme/util.py`:

```py
u = 1
```

`acme/util.py`:

```py
u = "project"  # error: [shadowed-first-party-module]
```

`src/main.py`:

```py
import acme.util

reveal_type(acme.util.u)  # revealed: Literal[1]
```

## A module and a portion of a namespace package

Python imports a module of the name before it makes a directory of the name a portion of a namespace
package, whether the two are in one directory or in two roots, and `by check` does the same. The
portion's modules are importable through neither.

```toml
[environment]
root = ["lib", "."]
```

`lib/plugins/extra.py`:

```py
x = 1  # no diagnostic
```

`plugins.py`:

```py
y = 1  # no diagnostic
```

`main.py`:

```py
import plugins

reveal_type(plugins.y)  # revealed: Literal[1]
```

`extra.py`:

```py
import plugins.extra  # error: [unresolved-import]
```

## A package and a portion of a namespace package

The build lays the portion's modules out in the package's directory, where python can import them as
modules of the package. `by check` takes the package alone, and so resolves no module of the
portion: an import of one is reported as unresolved, and python and `by check` agree on every name
`by check` resolves.

```toml
[environment]
root = ["lib", "."]
```

`lib/plugins/__init__.py`:

```py
```

`plugins/extra.py`:

```py
x = 1  # no diagnostic
```

`lib/main.py`:

```py
import plugins.extra  # error: [unresolved-import]
```

## A stub and its implementation

Python imports the implementation and never reads a stub, while `by check` reads the stub for the
implementation, wherever the two are, so a stub in one root and its implementation in another are
the pairing python and `by check` both expect.

```toml
[environment]
root = ["lib", "."]
```

`lib/config.pyi`:

```pyi
debug: bool
```

`config.py`:

```py
debug = False  # no diagnostic
```

`main.py`:

```py
from config import debug

reveal_type(debug)  # revealed: bool
```

## A stub package and its implementation package

The build lays both directories out as one, where each stub sits beside the module it describes, as
a package ships its stubs inline: python imports the package's modules, and a checker reads each
module's stub.

```toml
[environment]
root = ["lib", "."]
```

`lib/common/__init__.pyi`:

```pyi
name: str
```

`lib/common/a.pyi`:

```pyi
value: int
```

`common/__init__.py`:

```py
name = "common"  # no diagnostic
```

`common/a.py`:

```py
value = 1  # no diagnostic
```

`main.py`:

```py
import common.a

reveal_type(common.name)  # revealed: str
reveal_type(common.a.value)  # revealed: int
```

## A stub module and an implementation package

`by check` reads a stub module as a module and a stub package as a package, so a stub agrees with an
implementation of its own kind alone. A stub module in one root and an implementation package in
another are reported.

```toml
[environment]
root = ["lib", "."]
```

`lib/config.pyi`:

```pyi
debug: bool
```

`config/__init__.py`:

```py
debug = False  # error: [shadowed-first-party-module]
```

`config/extra.py`:

```py
```

## A stub package and an implementation module

Likewise, a stub package in one root and an implementation module in another are reported.

```toml
[environment]
root = ["lib", "."]
```

`lib/tools/__init__.pyi`:

```pyi
debug: bool
```

`tools.py`:

```py
debug = False  # error: [shadowed-first-party-module]
```

## A name inside a stub package and its implementation package

Python searches the package's one directory for a name inside it, where a stub module beside a
portion of a namespace package is no module python imports: python makes a namespace package of the
portion, while `by check` reads the stub module.

```toml
[environment]
root = ["lib", "."]
```

`lib/shared/__init__.pyi`:

```pyi
```

`lib/shared/util.pyi`:

```pyi
x: int  # error: [shadowed-first-party-module]
```

`shared/__init__.py`:

```py
```

`shared/util/extra.py`:

```py
x = 1  # no diagnostic
```

## A stub for an extension module

`by check` cannot read an extension module, so it reads the stub, in whichever root it is.

```toml
[environment]
root = ["lib", "."]
```

`lib/fast.cpython-313-darwin.so`:

```text
```

`fast.pyi`:

```pyi
def run() -> int: ...  # no diagnostic
```

## A stub of an installed package

A stub in a module root describes what python imports where nothing in the tree or `PYTHONPATH`
provides the name, as it imports the installed package here, so the two agree.

```toml
[environment]
root = ["lib", "."]
python = "/.venv"
```

`/.venv/pyvenv.cfg`:

```cfg
home = /do/re/mi//cpython-3.13.2-macos-aarch64-none/bin
```

`/do/re/mi//cpython-3.13.2-macos-aarch64-none/bin/python`:

```text
```

`/.venv/<path-to-site-packages>/fetch/__init__.py`:

```py
timeout = 1
```

`lib/fetch/__init__.pyi`:

```pyi
timeout: int  # no diagnostic
```

## A stub module of an installed package

A stub module describes no package, so where python imports an installed package of the name, the
stub is reported.

```toml
[environment]
root = ["lib", "."]
python = "/.venv"
```

`/.venv/pyvenv.cfg`:

```cfg
home = /do/re/mi//cpython-3.13.2-macos-aarch64-none/bin
```

`/do/re/mi//cpython-3.13.2-macos-aarch64-none/bin/python`:

```text
```

`/.venv/<path-to-site-packages>/fetch/__init__.py`:

```py
timeout = 1
```

`lib/fetch.pyi`:

```pyi
timeout: int  # error: [shadowed-first-party-module]
```

## A builtin module

Python imports a builtin module before it searches any directory, and `by check` never lets a module
of a root shadow one either, so both take the builtin `sys`.

```toml
[environment]
root = ["lib", "."]
```

`lib/sys.py`:

```py
argv = 1  # no diagnostic
```

## Two stubs of one name

`by check` reads the stub of the root it searches first, and python imports the implementation and
never reads a stub, so the two agree. The build refuses the two stubs all the same, as two files it
lays out at one path.

```toml
[environment]
root = ["lib", "stubs", "."]
```

`lib/config.pyi`:

```pyi
debug: bool
```

`stubs/config.pyi`:

```pyi
debug: int  # no diagnostic
```

`config.py`:

```py
debug = False  # no diagnostic
```

## A stub without an implementation

Python never reads a stub, so where nothing implements the name, python imports the portion of a
namespace package another root provides, while `by check` reads the stub.

```toml
[environment]
root = ["lib", "."]
```

`lib/plugins.pyi`:

```pyi
# snapshot: shadowed-first-party-module
x: int
```

```snapshot
error[shadowed-first-party-module]: Module `plugins` resolves to another module once the project is built
 --> src/lib/plugins.pyi:2:1
  |
2 | x: int
  | ^
info: `by check` resolves `plugins` to the stub `/src/lib/plugins.pyi`
info: once `by build` or `by run` lays the project out, python imports `plugins` as a namespace package
info: the build lays the project's module roots out in one directory, which python searches before `PYTHONPATH`, the standard library and the installed packages, and in each directory it imports a package before a module of one name and a module before a namespace package, and never reads a stub
```

`plugins/extra.py`:

```py
y = 1  # no diagnostic
```

## An extension module without a stub

Python imports an extension module before it makes a directory of its name a portion of a namespace
package, while `by check`, which cannot read the extension module, takes the namespace package. The
extension module is no file `by check` reads, so the name is reported in a module inside the
portion.

```toml
[environment]
root = ["lib", "."]
```

`lib/fast.cpython-313-darwin.so`:

```text
```

`fast/extra.py`:

```py
# snapshot: shadowed-first-party-module
y = 1
```

```snapshot
error[shadowed-first-party-module]: Module `fast` resolves to another module once the project is built
 --> src/fast/extra.py:2:1
  |
2 | y = 1
  | ^
info: `by check` resolves `fast` to a namespace package
info: once `by build` or `by run` lays the project out, python imports `fast` from `/src/lib/fast.cpython-313-darwin.so`
info: the build lays the project's module roots out in one directory, which python searches before `PYTHONPATH`, the standard library and the installed packages, and in each directory it imports a package before a module of one name and a module before a namespace package, and never reads a stub
```

## A source module and an extension module

Python imports an extension module before a source module of its name, while `by check`, which
cannot read the extension module, resolves the name to the source module. The extension module is no
file `by check` checks, so the clash is reported in the source module.

```toml
[environment]
root = ["lib", "."]
```

`lib/fast.cpython-313-darwin.so`:

```text
```

`fast.py`:

```py
# snapshot: shadowed-first-party-module
x = 1
```

```snapshot
error[shadowed-first-party-module]: Module `fast` resolves to another module once the project is built
 --> src/fast.py:2:1
  |
2 | x = 1
  | ^
info: `by check` resolves `fast` to `/src/fast.py`
info: once `by build` or `by run` lays the project out, python imports `fast` from `/src/lib/fast.cpython-313-darwin.so`
info: the build lays the project's module roots out in one directory, which python searches before `PYTHONPATH`, the standard library and the installed packages, and in each directory it imports a package before a module of one name and a module before a namespace package, and never reads a stub
```

## A package with a compiled initializer and an extension module

Python imports the package, through its compiled initializer, before the extension module, while
`by check`, which reads neither, takes the namespace package of the directory. The name is reported
in a module inside it, which `by check` does read.

```toml
[environment]
root = ["lib", "."]
```

`lib/fast.cpython-313-darwin.so`:

```text
```

`fast/__init__.cpython-313-darwin.so`:

```text
```

`fast/extra.py`:

```py
x = 1  # error: [shadowed-first-party-module]
```

## A directory of bytecode beside an extension module

The module inside a namespace package the name is reported in is the first `by check` reads,
wherever it is below the portion.

```toml
[environment]
root = ["lib", "."]
```

`lib/fast.cpython-313-darwin.so`:

```text
```

`fast/a.pyc`:

```text
```

`fast/sub/b.py`:

```py
x = 1  # error: [shadowed-first-party-module]
```

Where `by check` reads no module of what it resolves the name to, nor any of what python imports,
such as two extension modules, nothing is reported, and only `by build` and `by run` refuse the
project.

## Compiled modules beside a directory of stubs

Python imports one of the compiled modules, and `by check`, which reads neither, takes the namespace
package of the directory, so the clash is reported in the stubs inside it.

```toml
[environment]
root = ["lib", "compiled", "."]
```

`lib/fast.cpython-313-darwin.so`:

```text
```

`compiled/fast.pyc`:

```text
```

`fast/a.pyi`:

```pyi
x: int  # error: [shadowed-first-party-module]
```

## A stub package holding a source module

A directory with only a stub for an initializer is no package to python, so the build laying it out
in the directory of a package makes the source modules inside it importable through the package, as
a portion's would be. `by check` takes the package alone, and resolves none of them.

```toml
[environment]
root = [".", "lib"]
```

`tools/__init__.py`:

```py
x = 1  # no diagnostic
```

`lib/tools/__init__.pyi`:

```pyi
x: int
```

`lib/tools/extra.py`:

```py
y = 1  # no diagnostic
```

`main.py`:

```py
import tools.extra  # error: [unresolved-import]
```

## A stub package holding a source module, searched first

With the stub package's root searched first, `by check` reads the stub package for the package
python imports, and the source module inside it, which python imports through the package.

```toml
[environment]
root = ["lib", "."]
```

`tools/__init__.py`:

```py
x = 1  # no diagnostic
```

`lib/tools/__init__.pyi`:

```pyi
x: int
```

`lib/tools/extra.py`:

```py
y = 1  # no diagnostic
```

`main.py`:

```py
import tools.extra  # no diagnostic
```

## One root providing a name twice

A module and a package of one name in one root are python's own layout, which `by check` reads as
python does: the package is imported.

`x.by`:

```by
a = 1  # no diagnostic
```

`x/__init__.by`:

```by
b = 1  # no diagnostic
```

## A directory of data provides no module

A directory holding no module is no package of its name, so it shadows nothing.

```toml
[environment]
root = ["lib", "."]
```

`lib/assets.py`:

```py
x = 1  # no diagnostic
```

`assets/logo.svg`:

```text
<svg/>
```

## A directory the build leaves out

The build never lays out a directory named `build`, `out`, `target`, `env` or `__pycache__`, while
`by check` resolves a module inside one as it does any other. Here `by check` takes the package
`build` from `lib`, while python imports `build.py`, the only `build` the build lays out, so the
module is reported as any other module and package of one name are.

```toml
[environment]
root = ["lib", "."]
```

`lib/build/__init__.py`:

```py
v = "pkg"
```

`build.py`:

```py
v = 1  # error: [shadowed-first-party-module]
```

`main.py`:

```py
import build  # no diagnostic

reveal_type(build.v)  # revealed: Literal["pkg"]
```

## A module only a directory the build leaves out provides

A module the build leaves out by a rule of its own, as it leaves out a directory named `build`, or
of the project's configuration, is no module of the program. Where python finds nothing else of its
name, nothing is reported: a program `by check` passes that imports it fails to import it.

`env/__init__.py`:

```py
v = 1  # no diagnostic
```

## A namespace package holding no module

A namespace package `by check` reads where python finds nothing is no disagreement of its own: the
names inside it are asked about in turn, so one holding no module, as a directory of bytecode caches
holds none, is never reported.

```toml
[environment]
root = ["lib", "."]
```

`lib/__pycache__/main.cpython-313.pyc`:

```text
```

`__pycache__/conftest.cpython-313.pyc`:

```text
```

`main.py`:

```py
import os  # no diagnostic
```

## A directory the build leaves out, inside a namespace package

Inside portions of a namespace package, such a directory is read as it is at the top of the roots.

```toml
[environment]
root = ["lib", "."]
```

`lib/ns/build/__init__.py`:

```py
v = "pkg"
```

`ns/build.py`:

```py
v = 1  # error: [shadowed-first-party-module]
```

`ns/other.py`:

```py
```

`main.py`:

```py
import ns.build  # no diagnostic
import ns.other  # no diagnostic

reveal_type(ns.build.v)  # revealed: Literal["pkg"]
```

## A file that is no extension module of the name

Python finds an extension module as its name followed by one of the interpreter's extension
suffixes, such as `.cpython-313-darwin.so`, `.abi3.so` or `.so`. `config.b.so` is no such file of
`config`, so it provides no module `config`.

```toml
[environment]
root = ["lib", "."]
```

`lib/config.b.so`:

```text
```

`config.py`:

```py
debug = False  # no diagnostic
```

## A root nested in another

A file below a root nested in another belongs to the nested root alone, as the build lays it out, so
the directory of the nested root provides no name in the root holding it.

```toml
[environment]
root = ["src", "."]
```

`src/src.py`:

```py
x = 1  # no diagnostic
```

`src/app/__init__.py`:

```py
```

`main.py`:

```py
import app  # no diagnostic
import src  # no diagnostic
```

## A module below no root

The build lays a file below no module root out relative to the project root, in the one directory it
lays the roots out in, though `by check` never searches the project root unless it is a root. Here
`by check` reads `util` as a namespace package of `lib`, while python imports `util.py`, a module,
before the portion beside it.

```toml
[environment]
root = ["lib"]
```

`lib/util/helpers.py`:

```py
h = "helpers"
```

`util.py`:

```py
v = 1  # error: [shadowed-first-party-module]
```

`lib/main.py`:

```py
from util import helpers  # no diagnostic

reveal_type(helpers.h)  # revealed: Literal["helpers"]
```
