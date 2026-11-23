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

`by build`, `by run` and `by compile` lay the project out as it is, every file at its path below the
project root, and the program is given the project's search paths on `PYTHONPATH` in the order
`by check` reads them: `environment.extra-paths`, then the program's own `PYTHONPATH`, then the
`environment.root` entries. Ahead of them all, python puts the directory a program runs from: the
project root for a module run as `python -m` runs one, and a script's own directory for a script. In
each directory, python imports a package before a module of one name, an extension module before a
source and a module before a namespace package, and it never reads a stub. `by check` searches the
same directories but not the one at the head, and takes the first module or package it finds. Where
the two take a name for different modules, the program runs other code than the code that was
checked: a name the project root provides is python's first, while `by check` reads it from the
project root only where the project root is a module root, and only in its place among them.

Python imports some modules of the standard library as it starts, before the program runs, such as
`os` and the `stat` it imports, and a module run imports `runpy` first, and more with it. An import
of one takes the module already imported, whatever a directory of `sys.path` holds, so a module of
the project of such a name, on any version of python from the one checked for, is never imported.

The two agree where they take the same module file or the same package, and where `by check` reads a
stub (`.pyi` or `.byi`) of the kind of module python imports: a stub module for a module, a stub
package for a package. So a module in one root beside a namespace package in another, or a stub in
one root beside its implementation in another, is not reported. A package of one root and a
directory of its name in another are one package to neither: both take the first, and an import of a
module of the other is reported as unresolved.

A module `by check` resolves where python finds nothing of its name is reported too, as a program
`by check` passes would fail to import it: one of an extra search path or a module root outside the
project, which the build never lays out, at each import of it. A source an ignore file hides, which
the build never transpiles, is refused by `by build` and `by run`, but not reported: `by check`
reads an ignore file only to choose the files it checks. Not so a module the build leaves out by a
rule: one the project excludes, or `build.exclude` does where it is no basedpython source, one in a
hidden directory or in one named `build`, `out`, `target`, `env`, `site-packages`, `.pytest_cache`
or `__pycache__`, and a symlink, which `by check` reads through and the build never lays out, which
says it is no module of the program, though an import of one is reported. Nor a stub, which declares
a module the program gets by other means, as an extension module built after the project. A
namespace package python finds nothing of is no disagreement of its own: the names inside it are
asked about in turn.

A file below no module root and no extra search path is no module an import can name, so it runs
only as a script, with its own directory at the head. Each name the program it starts imports, what
the script imports and what each module of the project it imports imports in turn, is asked about
with that directory first, and reported at the import of the script that brings it in.

A file below module roots nested in one another is a module of each of them: `lib/mod.py` of the
roots `.` and `lib` is `lib.mod` and `mod`. `by check` reads it as the name the first of them gives
it, and resolves its relative imports against that name, while python resolves them against the name
the program imports it as, so `import mod` runs it in no package, where `from . import other` fails.
Such an import is reported where python fails a relative import of the module, or takes one for
another module than `by check` does, and so is one where a module python runs as another name
through a relative import does.

`by build` and `by run` refuse a project with such a module, whether or not the rule is enabled,
asking the same question of the project as they lay it out, unless a suppression comment suppresses
each report of it. An import in `if TYPE_CHECKING:`, which the program never runs, is not asked
about. Any other is, and is reported in code `by check` takes for unreachable too: it reads the code
as it runs on one version of python, with `TYPE_CHECKING` true, while the program runs on every
version from that one on, with `TYPE_CHECKING` false, so the `else` of `if TYPE_CHECKING:` runs, and
so can `if sys.version_info >= (3, 14):`. It cannot tell such code from code that never runs, as
`if sys.version_info < (3, 9):` in a project for python 3.12 and later, so an import in either is
reported, and refused. `by run` given a script by its path asks it of the names that script's
program imports, with the script's own directory at the head, even of a module of a module root,
which `by check` reads as a module, with the project root at the head. A module of the standard
library or the installed packages imports what it imports unasked.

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

Run from the project root, python imports the package, while `by check` reads `lib` first. Rename or
remove one of the two modules. Keeping the module `by check` resolves out of the build with
`build.exclude` is no fix, as `by check` still resolves it.
