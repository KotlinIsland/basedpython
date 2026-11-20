## What it does

Checks for a module name that `by check` resolves to another module than python imports once
`by build` or `by run` has laid the project out, such as a `lib/config.by` beside a
`config/__init__.by` at the project root when `lib` and the project root are both module roots (see
`environment.root`). It is reported in the module python imports instead, where that is a source of
the project, and otherwise in the module `by check` resolves the name to, or, for a package without
an initializer, in the first module `by check` reads inside it. Where `by check` reads no module of
either, as of two extension modules, it is reported nowhere, and only `by build` and `by run` refuse
the project.

## Why is this bad?

`by build`, `by run` and `by compile` lay every module root inside the project out in one directory,
and each file below no module root relative to the project root, and run python with that directory
first on `sys.path`, followed by `PYTHONPATH`, the standard library and the installed packages. In
each directory, python imports a package before a module of one name, an extension module before a
source and a module before a namespace package, and it never reads a stub. `by check` instead
searches `environment.extra-paths` and `PYTHONPATH`, then the `environment.root` entries in order,
then the standard library and the installed packages, editable installs among them, and takes the
first module or package it finds. Where the two take a name for different modules, the program runs
other code than the code that was checked.

The two agree where they take the same module file or the same package, and where `by check` reads a
stub (`.pyi` or `.byi`) of the kind of module python imports: a stub module for a module, a stub
package for a package. So a module in one root beside a namespace package in another, or a stub in
one root beside its implementation in another, is not reported. Inside a package that python makes
of the directories of more than one root, `by check` resolves only the modules of the package it
takes, and an import of another is reported as unresolved.

A module `by check` resolves where python finds nothing of its name is reported too, as a program
`by check` passes would fail to import it: one of an extra search path or a module root outside the
project, which the build never lays out (python searches only the directories `PYTHONPATH` names,
after the tree), and a source an ignore file hides, which the build never transpiles. Not so a
module the build leaves out by a rule: one the project excludes, or `build.exclude` does where it is
no basedpython source, one in a hidden directory or in one named `build`, `out`, `target`, `env`,
`site-packages` or `__pycache__`, and a symlink, which `by check` reads through and the build never
lays out, which says it is no module of the program. Nor a stub, which declares a module the program
gets by other means, as an extension module built after the project. A namespace package python
finds nothing of is no disagreement of its own: the names inside it are asked about in turn.

`by build` and `by run` refuse a project with such a module, whether or not the rule is enabled,
asking the same question of the tree as they lay it out.

## Examples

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
debug = True  # error
```

Rename or remove one of the two modules. Keeping the module `by check` resolves out of the build
with `build.exclude` is no fix, as `by check` still resolves it.
