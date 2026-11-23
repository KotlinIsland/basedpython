## What it does

Checks a project packaged with `basedpython.build`, the `build-backend` of its `pyproject.toml`, for
a module name that `by check` resolves to another module than python imports once a wheel of the
project is installed, and for a module the wheel ships that imports one it does not ship. A name the
packages provide is reported as `shadowed-first-party-module` reports one, and an import of an
unshipped module at the import.

## Why is this bad?

A wheel installs the packages of the project's packaging roots, the module roots it declares, or the
project root where it declares none, into one directory among the installed packages. A package two
roots provide is one package there, and a module outside a package, at the top of a packaging root,
or below no packaging root, is not shipped at all. Python searches the installed packages after
`PYTHONPATH` and the standard library, so a package named as a module of the standard library's, of
any version of python from the one checked for, is never imported there. Every other distribution
installs into the same directory, so a package another distribution of the checked environment
installs too, other than the project's own, is one of the two overwriting the other's files.
`by check` searches the module roots ahead of the standard library and reads a package of the first
root alone, so a program it passes would, installed, run other code than it checked, or fail to
import a module it resolved.

`uv build` refuses to package a project with such a module, whether or not the rule is enabled,
asking the same question, unless a suppression comment suppresses each report of it. An import in
`if TYPE_CHECKING:`, which the program never runs, is not asked about. Any other is, and is reported
in code `by check` takes for unreachable too, as `shadowed-first-party-module` explains.

## Examples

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
x = 1
```

`src/app/__init__.by`:

```by
import helpers  # error
```

Move `helpers` into a package the wheel ships, or out of the module the wheel ships.
