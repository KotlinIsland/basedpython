# packages without `__init__.by`

under `src/`, a directory that contains a basedpython module is a package. it does not need an
`__init__.by`, and the build creates the `__init__.py` that python needs:

```text
src/app/main.by
src/app/util/text.by
```

```by
# src/app/main.by
from app.util.text import shout
```

`by build` creates these, among other files:

```text
build/src/app/__init__.py
build/src/app/main.py
build/src/app/util/__init__.py
build/src/app/util/text.py
```

both `__init__.py` files are empty. `app` and `app.util` are regular packages, for the type
checker and at runtime. `by run` and `by compile` also create the files in their output, and
`by transpile <dir>` creates them in the source tree, next to the python files

## which directories are packages

a directory is a package when all of these are true:

- it is below a [package root](#package-roots), which is `src/` by default
- it contains a `.by` or `.byi` file, directly or in a subdirectory
- python can import the names of the file and of the directories that lead to it

for example:

```text
src/app/core/engine.by
src/app/static/logo.png
src/my-data/table.by
src/tools/run.py
tests/test_engine.by
```

| directory        | is a package | because                                                      |
| ---------------- | ------------ | ------------------------------------------------------------ |
| `src/app`        | yes          | `core/engine.by` is below it                                 |
| `src/app/core`   | yes          | it contains `engine.by`                                      |
| `src/app/static` | no           | it contains no module                                        |
| `src/my-data`    | no           | `my-data` cannot be imported                                 |
| `src/tools`      | no           | it contains only python, so it is a python namespace package |
| `tests`          | no           | it is not below a package root                               |

a package root itself is never a package. installed packages are not affected, only the
project's own directories

## package roots

the package root is `src/`, unless [`environment.package-roots`](../configuration.md) is set. a
project without a `src/` directory can use its own root:

```toml
[tool.basedpython.environment]
package-roots = ["."]
```

every directory of the project that contains a basedpython module is then a package, including
`tests/` and `scripts/`. the linter uses the same setting

a package root has to be a module root, or it is reported as `invalid-package-root`. the module
roots are `src/` and the project root, unless `environment.root` is set. a directory below
several module roots belongs to the deepest one, so `package-roots = ["."]` does not include
the directories below `src/`

in a uv workspace, with uv workspace discovery on (`TY_UV=1`), the `src/` directory of each
member is a module root and a package root too. this applies when the project is the root of the
workspace and sets neither `environment.root` nor `environment.package-roots`

## modules that python resolves differently

a build keeps every file at its path relative to the project root. python searches for a module in this order:

1. the directory that the program runs from: the project root for a module, or the script's own
    directory for a script
1. `environment.extra-paths`
1. `PYTHONPATH`
1. the module roots
1. the standard library and the installed packages

the type checker does not search the first of these. so a module in the project root can be
imported by python in place of the one that was checked:

```text
lib/config.by
config/__init__.by
```

here, with `lib` and the project root as module roots, the type checker resolves `config` to
`lib/config.by`, and python imports `config/__init__.by`

this is reported as `shadowed-first-party-module`, and `by build` and `by run` fail, unless a
suppression comment suppresses every report. to fix it, rename or remove one of the modules.
leaving one out of the build with `build.exclude` does not fix it

these are also reported:

- a module with the name of a standard library module that python imports when it starts, such as
    `stat`
- an import of a module that python will not find, because it is outside the project (in an extra
    search path or a module root) or is left out of the build
- an import that a script in no module root causes python to resolve to a file next to the
    script. a `scripts/app.by` that imports a package `app` from `src` would import itself

these are not reported:

- an import inside `if TYPE_CHECKING:`
- a module in one root and a namespace package of the same name in another, because python also
    prefers the module. the exception is a compiled module without a stub
- a stub in one root and its implementation in another
- a package in one root and a directory of the same name in another. python uses the first, and
    cannot import the modules of the second
- a stub without an implementation

a module in a module root that is inside another module root has two names. with the roots `src`
and `src/inner`, `src/inner/mod.by` is both `mod` and `inner.mod`, and runs twice if both
names are imported

two cases are not detected:

- a file run by its path, `by run src/app/main.by`, is checked by `by run` but not by `by check`
    or `by build`
- a module next to a script can replace one that the standard library or an installed package
    imports

## a name a wheel installs differently

a wheel puts the packages of all module roots into one directory, among the other installed
packages. modules that are not in a package are left out. for a project with `basedpython.build`
as its build backend, these are reported as `unshippable-first-party-module`:

- a module that two module roots contain, such as `lib/app/config.by` and `src/app/config.by`
- a package with the name of a standard library module, because python imports the standard
    library's
- a package that another installed distribution also contains, because one would overwrite the
    other
- an import of a project module that is not in the wheel, from one that is

`uv build` fails for such a project, even when the rule is disabled, unless a suppression
comment suppresses every report

## writing an `__init__.by`

a package can still have an `__init__.by`. it runs when the package is imported, and is the
place for the package's [exports](export-imports.md) and [module api rules](module-api.md):

```by
# src/app/__init__.by
from .core.engine export Engine
```

outside a package root, a directory needs one to be a regular package

## namespace packages

a namespace package is one that python assembles from every directory of its name on the search
path. it is used for plugin directories that several distributions add to. to keep a directory a
namespace package, list it in [`environment.namespace-packages`](../configuration.md):

```toml
[tool.basedpython.environment]
namespace-packages = ["src/acme/plugins"]
```

- the build does not create an `__init__.py` in it. a directory below it that contains a module
    is still a regular package
- an entry that is not a directory below a package root, or that has an `__init__` file, is
    reported as `invalid-namespace-package`
- a wheel includes a namespace package only when it is listed. this also applies to a directory
    that contains only python files. importing one that is not included is reported as
    `unshippable-first-party-module`
- a namespace package has no `by.typed` marker. the packages inside it have their own

## differences from python

in python, a directory without an `__init__.py` is a namespace package. a basedpython package is
a regular package, which behaves differently:

- it is found before an installed package of the same name. python prefers any regular package on
    the search path to a namespace package that comes earlier
- it is found before a module of the same name, so `import app` imports `src/app/` and not
    `src/app.by`
- its `__file__` is the path of the created `__init__.py`. for a namespace package it is `None`

## converting python

[`by transpile --reverse`](../getting-started.md#converting-python-to-basedpython) keeps each
package of a project the kind it was:

- an empty `__init__.py` below a package root is removed when the directory is a package without
    it, and kept when it is the only file
- a directory without an `__init__.py` that would become a package is added to
    `environment.namespace-packages`, in the project's `basedpython.toml`, `ty.toml` or
    `pyproject.toml`
- an `__init__.pyi` without an `__init__.py` is kept, and the directory is added to
    `environment.namespace-packages` too
