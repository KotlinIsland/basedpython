# packages without `__init__.by`

below `src/`, a directory holding a basedpython module is a package. it needs no
`__init__.by`, and the build writes the `__init__.py` python needs:

```text
src/app/main.by
src/app/util/text.by
```

```by
# src/app/main.by
from app.util.text import shout
```

`by build` writes:

```text
build/app/__init__.py
build/app/main.py
build/app/util/__init__.py
build/app/util/text.py
```

both initializers are empty. `app` and `app.util` are regular packages to the
checker and to python alike, and a wheel ships `app`. `by run` and `by compile`
write them into their trees too, and `by transpile <dir>` writes them beside the
python it puts in the source tree

## which directories are packages

a directory is a package when it is below a package root and holds a basedpython
module at any depth: a `.by` or `.byi` file whose name python can import, reached
through directories whose names it can import

so in

```text
src/app/core/engine.by
src/app/static/logo.png
src/my-data/table.by
src/tools/run.py
tests/test_engine.by
```

`app` and `app.core` are packages. `app.static` holds no module and is left as it
is. `my-data` is not a name python can import. `tools` holds only python, and
keeps python's meaning: it is a namespace package. `tests` is not below a package
root, so it is a folder of test modules, as it is in python, and runs by path

a package root itself is never a package, and neither is anything installed into
the environment: only the project's own directories are built

## package roots

the package root is `src/` unless
[`environment.package-roots`](../configuration.md) says otherwise. each one has to
be a module root: `src/` and the project root are, unless `environment.root` names
others. a directory is measured from the deepest module root holding it, so a
project without a `src/` directory names its own root:

```toml
[tool.basedpython.environment]
package-roots = ["."]
```

every directory of that project holding a basedpython module is then a package,
`tests/` and `scripts/` included. the linter reads the same setting, so the two
agree on which directories are packages. an entry that is not a module root is
reported as `invalid-package-root`

with uv workspace discovery on (`TY_UV=1`), a project rooted at a uv workspace's
root that sets neither `environment.root` nor `environment.package-roots` takes
each member's `src/` as a module root and a package root too, so a member laid out
in `src/` is built as it would be as a project of its own. the member's other
layout directories are module roots as [`environment.root`](../configuration.md)
describes, and its own directory is not one

## a name python takes from elsewhere

the build lays the project out as it is, every file at its path below the
project root, and the program is given the project's search paths on
`sys.path` in the order the checker reads them: `environment.extra-paths`, then
the program's own `PYTHONPATH`, then the module roots, all ahead of the standard
library and the installed packages. ahead of them, python puts the directory
the program runs from: the project root for a module run as `python -m` runs
one there, and a script's own directory for a script. a name the project root
provides can then be another module to python than to the checker:

```text
lib/config.by
config/__init__.by
```

with `lib` and the project root both module roots, `by check` takes `config` from
the root it searches first, while python, searching the project root first,
imports the package. such a module is reported as `shadowed-first-party-module`,
and `by build` and `by run` refuse the project, unless a suppression comment
suppresses each report of it. an import in `if TYPE_CHECKING:`, which the
program never runs, is not asked about. renaming or removing one of the
two settles it; keeping the one the checker resolves out of the build with
`build.exclude` does not, as the checker still resolves it

python imports some modules of the standard library as it starts, before the
program runs, such as `os` and the `stat` it imports, and a module run imports
`runpy` first, and more with it. an import of one takes the module already
imported, so a module of the project of such a name, on any version of python
from the one checked for, is reported and refused too

python and the checker agree on a name where they take the same module or
package, and where the checker reads a stub (`.pyi` or `.byi`) of the kind of
module python imports, so these are not reported:

- a module in one root and a namespace package in another: python imports the
    module before a directory of its name, and so does the checker, unless the
    module is compiled (an extension module or bytecode) and has no stub, which
    the checker cannot read
- a stub in one root and its implementation in another, of the same kind: a stub
    module for a module, or a stub package for a package
- a package in one root and directories of its name in others: both take the
    first, and neither imports a module of the others, so the checker reports an
    import of one as unresolved

a module the checker resolves where python finds nothing of its name is reported
and refused too, as the program would fail to import it: one of an extra search
path or a module root outside the project, which the build never lays out, at
each import of it. a module the build leaves out by a rule is not reported: one
the project excludes, a basedpython source or stub an ignore file hides, which is
[no part of the project](../packaging.md#choosing-what-goes-in), one
`build.exclude` leaves out where it is no `.by` source, which the build transpiles
all the same, one in a hidden directory or in one named `build`, `out`, `target`,
`env`, `site-packages`, `.pytest_cache` or `__pycache__`, and a symlink, which the
checker reads through, which says it is no module of the program. an import of one
is reported, as the built program cannot import it. nor is a stub with nothing of
its name where python looks, which declares a module the program gets by other means

a namespace package the checker reads where python finds nothing, such as a
directory of bytecode caches, is not reported itself: the modules inside it are,
where python finds nothing of them either. an editable install of a directory of
the project stays where its `.pth` puts it, among the installed packages, where
the checker reads it too

a module of a module root below another is a module of both, as it is to python:
`src/inner/mod.by` of the roots `src` and `src/inner` is `mod`, and `inner.mod`
too, and imported by both names it runs twice

a file below no module root and no extra search path is no module an import can
name, so it runs only as a script, with its own directory at the head of
`sys.path`. the checker asks every name the program it starts imports, the
script's imports and those of each module of the project it imports in turn,
with that directory first, and reports one python takes otherwise at the import
of the script that brings it in: a `scripts/app.by` that imports `app`, a package
of `src`, imports itself. `by build` refuses the same, and `by run` given a
script by its path refuses what its own program imports, and nothing of a file
beside it that the program never imports

neither the checker nor the build can know of a module run by its path as a
script: it has its own directory at the head of `sys.path`, where the checker
reads it as a module, with the project root there. `by run` given one refuses a
name its program takes otherwise, while a built program started from its launcher
by such a path has nothing to say so. nor can either follow what the standard
library or the installed packages import: a module beside a script that one of
them imports is imported in its place

## a name a wheel installs differently

a wheel installs the packages of the project's packaging roots — the module roots
it declares, or the project root where it declares none — and the
[namespace packages](#namespace-packages) it declares there into one directory
among the installed packages, which python searches after `PYTHONPATH` and the
standard library, and ships no module outside a package. for a project whose
`pyproject.toml` names `basedpython.build` as its build backend, the checker
reports, as `unshippable-first-party-module`:

- a name two packaging roots provide, which the wheel installs into one
    directory, where python takes it otherwise than the checker, which reads the
    first root's
- a package named as a module of the standard library's, which python imports
    ahead of the installed wheel
- a package another distribution of the checked environment installs too, other
    than the project's own: the wheel installs into the same directory, and
    installing one overwrites the other's files
- an import, in a module the wheel ships, of a first-party module it does not
    ship: one at the top of a packaging root, or below no packaging root

`uv build` refuses to package such a project, whether or not the rule is enabled,
asking the same question, unless a suppression comment suppresses each report

## writing an `__init__.by` anyway

a package can still have one. it is the module that `import app` runs, so it is
where a package's [exports](export-imports.md) and its
[module api rules](module-api.md) go:

```by
# src/app/__init__.by
from .core.engine export Engine
```

an `__init__.by` with nothing in it says nothing a package without one does not.
outside a package root, a directory still needs one to be a regular package

## namespace packages

a namespace package is a package python assembles from every directory of its
name on the path, as it does for a plugin directory several distributions add
to. a directory below a package root declared in
[`environment.namespace-packages`](../configuration.md) stays one:

```toml
[tool.basedpython.environment]
namespace-packages = ["src/acme/plugins"]
```

the build writes no initializer for it. only the directory named is declared: a
directory below it holding a module is a package of its own, as each
distribution's part of a namespace package usually is. an entry that is not a
directory below a package root is reported as `invalid-namespace-package`, and so
is one that holds an initializer, which is a regular package whatever is declared

a wheel ships a namespace package declared at the top of a packaging root as a
directory without an initializer, the portion of it the distribution installs. a
directory of its name in another root is shipped where it is declared too. one
declared nowhere is not shipped, though python reads a directory holding only
python as a namespace package too, as it does a directory of tests or scripts: an
import of one from a module the wheel ships is reported as
`unshippable-first-party-module`. a namespace package holds no `by.typed` marker
of its own, which every distribution installing a portion of it would install:
the packages inside it hold theirs

## how it differs from python

in python a directory without an `__init__.py` is a namespace package, which
behaves differently from a regular one:

- **it does not shadow.** a regular package found anywhere on the path wins over
    a namespace package found earlier, so with `src/app/` and an installed
    `app/__init__.py`, python imports the installed one. a basedpython `app` is
    the project's
- **it does not outrank a module.** python looks for a package with an
    initializer before a module of the same name, so `src/app/` holding a module
    is what `import app` runs, not a `src/app.by` beside it
- **`__file__` is `None`.** for a basedpython package it is the path of the
    `__init__.py` the build wrote

## converting python

[`by transpile --reverse`](../getting-started.md#converting-python-to-basedpython)
keeps a project's packages what they were. below a package root, an empty
`__init__.py` converts to nothing when the directory is a package without it, and
is kept when it is all the directory holds. a directory with no `__init__.py`
that would become a package is declared in `environment.namespace-packages`, in
the project's `basedpython.toml`, `ty.toml` or `pyproject.toml`. a stub-only
`__init__.pyi` is kept: it makes the directory a package to a type checker alone
