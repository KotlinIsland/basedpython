# Modules the build lays out differently

`by build`, `by run` and `by compile` lay the project out as it is, every file at its path below the
project root, and give the program the extra search paths, its own `PYTHONPATH` and the first-party
roots on `sys.path`, in the order `by check` searches them, before the standard library and the
installed packages. Ahead of them all, python searches the directory it puts at the head of
`sys.path`, which is the project root for a module run as `python -m` runs one from there, and the
script's own directory for a script. In each directory, python imports a package before a module of
one name and a module before a namespace package, and never reads a stub. `by check` searches the
same directories, but the project root only where it is a root and in its place among them, and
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
info: python searches the directory at the head of `sys.path`, the project root for a module run, ahead of the project's search paths, which `by run` and the build's launcher put on `PYTHONPATH` in the order `by check` reads them, and in each directory it imports a package before a module of one name and a module before a namespace package, and never reads a stub
```

`main.by`:

```by
from config import debug

reveal_type(debug)  # revealed: False
```

## Two packages of one name

Python searches the project root first and imports its package, while `by check` takes the package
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

Python searches the project root first and imports the package before either module, while
`by check` takes the module of `lib`. The module of `vendor` is neither, and is not reported.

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
info: python searches the directory at the head of `sys.path`, the project root for a module run, ahead of the project's search paths, which `by run` and the build's launcher put on `PYTHONPATH` in the order `by check` reads them, and in each directory it imports a package before a module of one name and a module before a namespace package, and never reads a stub
```

## A package without an initializer

A directory holding a basedpython module below a package root is a package, which the build gives an
initializer, so python, searching the project root first, imports it before the module of its name
in `lib`. The build writes the initializer, so the name is reported in the module `by check`
resolves it to.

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
directory the initializer python imports. With the project root searched first by both, python and
`by check` both take the module of the name there, and neither reads the package.

```toml
[environment]
root = [".", "src"]
package-roots = ["src"]
```

`util.by`:

```by
x = 1  # no diagnostic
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

Where `by check` searches the root holding such a package first, it resolves the name to the
package, while python, searching the project root first, imports the module of the name there.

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
x = 1  # error: [shadowed-first-party-module]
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
there, nothing of the modules inside it. `by check` checks no file outside the project, so the name
is reported at each import of it.

```toml
[environment]
extra-paths = ["/vendor"]
```

`/vendor/helpers.py`:

```py
x = 1
```

`/vendor/tools/lint.py`:

```py
y = 1
```

`main.py`:

```py
import helpers  # error: [shadowed-first-party-module]
import tools.lint  # error: [shadowed-first-party-module]
```

## An editable install inside the project

An editable install of a directory of the project stays where its `.pth` puts it, among the
installed packages, where `by check` searches it too. Here both take `utils` from `src`, and neither
reads the package of the editable install.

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
v = 1  # no diagnostic
```

`src/main.py`:

```py
import utils

reveal_type(utils.v)  # revealed: Literal["module"]
```

## A name inside a namespace package of the installed packages

A namespace package can have portions in the installed packages and in the project. `by check` never
searches the project root unless it is a root, so here it takes `acme.util` from the installed
packages, while python searches the portion in the project root first, and imports the project's
`acme/util.py`.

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
import plugins.extra  # error: [import-not-found]
```

## A package and a portion of a namespace package

Python takes the package, wherever the portion is on `sys.path`, and so imports no module of the
portion, and neither does `by check`: an import of one is reported as unresolved.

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
import plugins.extra  # error: [import-not-found]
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

Python searches the package's directories for a name inside it, where a stub module beside a portion
of a namespace package is no module python imports: python makes a namespace package of the portion,
while `by check` reads the stub module.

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
never reads a stub, so the two agree.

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
info: python searches the directory at the head of `sys.path`, the project root for a module run, ahead of the project's search paths, which `by run` and the build's launcher put on `PYTHONPATH` in the order `by check` reads them, and in each directory it imports a package before a module of one name and a module before a namespace package, and never reads a stub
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
info: python searches the directory at the head of `sys.path`, the project root for a module run, ahead of the project's search paths, which `by run` and the build's launcher put on `PYTHONPATH` in the order `by check` reads them, and in each directory it imports a package before a module of one name and a module before a namespace package, and never reads a stub
```

## A source module and an extension module

Python imports an extension module before a source module of its name, while `by check`, which
cannot read the extension module, resolves the name to the source module. Here python searches the
project root first, where the extension module is. The extension module is no file `by check`
checks, so the clash is reported in the source module.

```toml
[environment]
root = ["lib", "."]
```

`fast.cpython-313-darwin.so`:

```text
```

`lib/fast.py`:

```py
# snapshot: shadowed-first-party-module
x = 1
```

```snapshot
error[shadowed-first-party-module]: Module `fast` resolves to another module once the project is built
 --> src/lib/fast.py:2:1
  |
2 | x = 1
  | ^
info: `by check` resolves `fast` to `/src/lib/fast.py`
info: once `by build` or `by run` lays the project out, python imports `fast` from `/src/fast.cpython-313-darwin.so`
info: python searches the directory at the head of `sys.path`, the project root for a module run, ahead of the project's search paths, which `by run` and the build's launcher put on `PYTHONPATH` in the order `by check` reads them, and in each directory it imports a package before a module of one name and a module before a namespace package, and never reads a stub
```

## A source module searched before an extension module

With the source module in the project root, python searches it first and imports it, which is the
module `by check` resolves the name to, the extension module being one it cannot read.

```toml
[environment]
root = ["lib", "."]
```

`lib/quick.cpython-313-darwin.so`:

```text
```

`quick.py`:

```py
x = 1  # no diagnostic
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
import tools.extra  # error: [import-not-found]
```

## A stub package holding a source module, searched first

With the stub package's root searched first, `by check` reads the stub package, and the source
module inside it. Python, searching the project root first, imports the package there, which holds
no module of the name, so the program would fail to import the module `by check` resolves, which is
reported there.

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
y = 1  # error: [shadowed-first-party-module]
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

## A module python runs as another name

A file below roots nested in one another is a module of each of them. `by check` reads it as the
name the first of them gives it, and resolves its relative imports against that name, while python
resolves them against the name the program imports it as. Here `by check` reads `lib/mod.py` as
`lib.mod`, where `from . import other` imports `lib.other`, while `import mod` runs it as the
top-level module `mod`, which is in no package, so the import fails.

```toml
[environment]
root = [".", "lib"]
```

`lib/other.py`:

```py
v = 1
```

`lib/mod.py`:

```py
from . import other
```

`main.py`:

```py
# snapshot: shadowed-first-party-module
import mod
```

```snapshot
error[shadowed-first-party-module]: Module `mod` fails to import once the project is built
 --> src/main.py:2:1
  |
2 | import mod
  | ^^^^^^^^^^
info: `by check` resolves `mod` to `/src/lib/mod.py`
info: once `by build` or `by run` lays the project out, python imports `mod`, and runs `/src/lib/mod.py` as the module `mod`, which `by check` reads as `lib.mod`: there `from . import other` fails, as the module is in no package
info: python resolves a relative import against the package of the name it imports the module as, and `by check` against the package of the name the first of its search paths holding the module's file gives it
```

Imported as `lib.mod`, it runs as the module `by check` reads:

`checked.py`:

```py
import lib.mod  # no diagnostic
```

A relative import python resolves as `by check` does, to the same module, is no disagreement:

`lib/app/__init__.py`:

```py
```

`lib/app/sibling.py`:

```py
v = 1
```

`lib/app/mod.py`:

```py
from . import sibling
```

`app_main.py`:

```py
import app.mod  # no diagnostic
```

## A relative import above the top-level package of the name python runs a module as

Run as `pkg.sub`, `lib/pkg/sub.py` is in the top-level package `pkg`, so `from .. import top` goes
above it. A module python runs as another name through a relative import, as `pkg/__init__.py` runs
`lib/pkg/sub.py` as `pkg.sub`, is asked about in turn.

```toml
[environment]
root = [".", "lib"]
```

`lib/top.py`:

```py
v = 1
```

`lib/pkg/__init__.py`:

```py
from .sub import x
```

`lib/pkg/sub.py`:

```py
from .. import top

x = top.v
```

`main.py`:

```py
import pkg.sub  # error: [shadowed-first-party-module]
```

`through_package.py`:

```py
import pkg  # error: [shadowed-first-party-module]
```

## Modules that import each other through relative imports

While `import pkg.a` runs `lib/pkg/a.py`, `from . import a` in `lib/pkg/b.py` takes the `pkg.a`
still running as it is, so `pkg.b` finds nothing wrong there. `import pkg.b` on its own runs
`lib/pkg/a.py` in full, which fails.

```toml
[environment]
root = [".", "lib"]
```

`lib/top.py`:

```py
v = 1
```

`lib/pkg/__init__.py`:

```py
```

`lib/pkg/a.py`:

```py
from . import b
from .. import top
```

`lib/pkg/b.py`:

```py
from . import a
```

`main.py`:

```py
import pkg.a  # error: [shadowed-first-party-module]
import pkg.b  # error: [shadowed-first-party-module]
```

## A relative import python takes for another module

Run as `ns.b`, `lib/ns/b.py` is in the namespace package `ns`, which the project root provides a
portion of too, ahead of `lib`. So python takes `from . import c` for `ns/c.py`, while `by check`
reads it as `lib.ns.c`.

```toml
[environment]
root = [".", "lib"]
```

`ns/c.py`:

```py
v = "top"
```

`lib/ns/c.py`:

```py
v = "lib"
```

`lib/ns/b.py`:

```py
from . import c
```

`main.py`:

```py
# snapshot: shadowed-first-party-module
import ns.b
```

```snapshot
error[shadowed-first-party-module]: Module `ns.b` imports another module once the project is built
 --> src/main.py:2:1
  |
2 | import ns.b
  | ^^^^^^^^^^^
info: `by check` resolves `ns.b` to `/src/lib/ns/b.py`
info: once `by build` or `by run` lays the project out, python imports `ns.b`, and runs `/src/lib/ns/b.py` as the module `ns.b`, which `by check` reads as `lib.ns.b`: there `from . import c` imports `ns.c`, and python imports `ns.c` from `/src/ns/c.py`, while `by check` resolves `lib.ns.c` to `/src/lib/ns/c.py`
info: python resolves a relative import against the package of the name it imports the module as, and `by check` against the package of the name the first of its search paths holding the module's file gives it
```

## A relative import of a module the build leaves out

Where python finds nothing of a relative import under either name, as of a directory named `env`,
which the build never lays out, the disagreement is the module's own, reported at the import in the
module alone.

```toml
[environment]
root = [".", "lib"]
```

`lib/pkg/env/__init__.py`:

```py
v = 1
```

`lib/pkg/__init__.py`:

```py
from . import env  # error: [shadowed-first-party-module]
```

`main.py`:

```py
import pkg  # no diagnostic
```

## A stub beside a module python runs as another name

`by check` reads the stub in place of `lib/mod.py`, which is the module python runs, so it is the
relative imports of `lib/mod.py` that python resolves.

```toml
[environment]
root = [".", "lib"]
```

`lib/other.py`:

```py
v = 1
```

`lib/mod.pyi`:

```pyi
other: object
```

`lib/mod.py`:

```py
from . import other
```

`main.py`:

```py
import mod  # error: [shadowed-first-party-module]
```

## A module below no root

A file below no module root is in the project root, which python searches first for a program run
from it, though `by check` never searches the project root unless it is a root. Here `by check`
reads `util` as a namespace package of `lib`, while python imports `util.py`, a module, before the
portion beside it.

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

## A module python imports as it starts

Python imports some modules of the standard library as it starts, before the program runs, `stat`
among them, which `os` imports, and an import of one takes the module already imported, whatever a
directory of `sys.path` holds.

`stat.py`:

```py
# snapshot: shadowed-first-party-module
def hello() -> str:
    return "the project's"
```

```snapshot
error[shadowed-first-party-module]: Module `stat` resolves to another module once the project is built
 --> src/stat.py:2:1
  |
2 | def hello() -> str:
  | ^
info: `by check` resolves `stat` to `/src/stat.py`
info: once `by build` or `by run` lays the project out, python has imported the standard library's module `stat` as it starts, before the program runs
info: python searches the directory at the head of `sys.path`, the project root for a module run, ahead of the project's search paths, which `by run` and the build's launcher put on `PYTHONPATH` in the order `by check` reads them, and in each directory it imports a package before a module of one name and a module before a namespace package, and never reads a stub
```

`main.py`:

```py
import stat

stat.hello()
```

## A module a newer python imports as it starts

A program runs on every version of python from the one checked for, so a module is reported where
any of them imports one of its name as it starts: python 3.11 imports `threading` so for a module
run.

```toml
[environment]
python-version = "3.10"
```

`threading.py`:

```py
# snapshot: shadowed-first-party-module
def current() -> None: ...
```

```snapshot
error[shadowed-first-party-module]: Module `threading` resolves to another module once the project is built
 --> src/threading.py:2:1
  |
2 | def current() -> None: ...
  | ^
info: `by check` resolves `threading` to `/src/threading.py`
info: once `by build` or `by run` lays the project out, python has imported the standard library's module `threading` as it starts on python 3.11, before the program runs
info: python searches the directory at the head of `sys.path`, the project root for a module run, ahead of the project's search paths, which `by run` and the build's launcher put on `PYTHONPATH` in the order `by check` reads them, and in each directory it imports a package before a module of one name and a module before a namespace package, and never reads a stub
```

## A module python imports as it starts a module run

A module run imports `runpy` first, and with it `types`, which a script started from the project
root, as `python main.py` there, has not imported: a module run takes the standard library's, and a
script the project's, which `by check` takes for neither.

`types.py`:

```py
X = 1  # error: [shadowed-first-party-module]
```

## A script below no root

A file below no module root is no module an import of `by check` can name, so it runs only as a
script, and python runs a script with its own directory at the head of `sys.path`. Here
`scripts/app.py` imports `app`, which `by check` reads as the package of `lib`, while python imports
the script itself from its directory.

```toml
[environment]
root = ["lib"]
```

`lib/app/__init__.py`:

```py
def main() -> None: ...
```

`scripts/app.py`:

```py
# snapshot: shadowed-first-party-module
import app

app.main()
```

```snapshot
error[shadowed-first-party-module]: Module `app` resolves to another module once the project is built
 --> src/scripts/app.py:2:1
  |
2 | import app
  | ^^^^^^^^^^
info: `by check` resolves `app` to `/src/lib/app/__init__.py`
info: once `by build` or `by run` lays the project out, python imports `app` from `/src/scripts/app.py`
info: python searches the directory at the head of `sys.path`, the script's own directory, ahead of the project's search paths, which `by run` and the build's launcher put on `PYTHONPATH` in the order `by check` reads them, and in each directory it imports a package before a module of one name and a module before a namespace package, and never reads a stub
```

## An import only a type checker runs

An import in `if TYPE_CHECKING:` never runs in the program, so python never takes the name it names.

```toml
[environment]
root = ["lib"]
```

`lib/app/__init__.py`:

```py
def main() -> None: ...
```

`scripts/app.py`:

```py
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    import app  # no diagnostic
```

## An import in code `by check` takes for unreachable

`by check` reads the code as it runs on one version of python, with `TYPE_CHECKING` true, while the
program runs on every version from that one on, with `TYPE_CHECKING` false. An import in code it
takes for unreachable can still run, so it is reported there too. Here python imports `app` from the
script's directory on python 3.14, and on any version in the `else` of `if TYPE_CHECKING:`.

```toml
[environment]
root = ["lib"]
python-version = "3.12"
```

`lib/app/__init__.py`:

```py
def main() -> None: ...
```

`scripts/app.py`:

```py
print("a tool")
```

`scripts/newer.py`:

```py
import sys

if sys.version_info >= (3, 14):
    import app  # error: [shadowed-first-party-module]
```

`scripts/fallback.py`:

```py
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    pass
else:
    import app  # error: [shadowed-first-party-module]
```

A name is reported at the first import of it, wherever that is, even in code that never runs, which
`by check` cannot tell from code that runs on a newer python:

`scripts/older.py`:

```py
import sys

if sys.version_info < (3, 9):
    import app  # error: [shadowed-first-party-module]
import app  # no diagnostic
```

## The program a script runs

Each module the script's program imports is imported with the script's directory at the head of
`sys.path` too. Here `lib/tasks.py` imports `app`, which python takes from the module beside the
script, so the name is reported at the import of the script that brings `lib/tasks.py` in.

```toml
[environment]
root = ["lib"]
```

`lib/app/__init__.py`:

```py
def main() -> None: ...
```

`lib/tasks.py`:

```py
import app  # no diagnostic

def go() -> None:
    app.main()
```

`scripts/app.py`:

```py
print("a tool")
```

`scripts/run.py`:

```py
import tasks  # error: [shadowed-first-party-module]

tasks.go()
```

## A module beside a script

A module beside a script that its program never imports is nothing to the script.

```toml
[environment]
root = ["lib"]
```

`lib/app/__init__.py`:

```py
def main() -> None: ...
```

`scripts/app.py`:

```py
print("a tool")
```

`scripts/deploy.py`:

```py
import sys  # no diagnostic

print("deploying", sys.argv)
```
