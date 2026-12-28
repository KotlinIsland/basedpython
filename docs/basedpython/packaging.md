# packaging

a basedpython project builds into an ordinary python wheel. name the build
backend in `pyproject.toml`:

```toml
[build-system]
requires = ["basedpython"]
build-backend = "basedpython.build"

[[tool.uv.index]]
name = "basedpython"
url = "https://kotlinisland.github.io/basedpython/simple/"
explicit = true

[tool.uv.sources]
basedpython = { index = "basedpython" }
```

stable releases of the backend are on pypi, so `[build-system]` is all a project needs. the other two
tables take it from basedpython's package index, which also has
[pre-releases and wheels for more architectures](getting-started.md#pre-releases-and-other-architectures).
`uv build` reads them for `requires` as well

and build it:

```sh
uv build
```

that writes a wheel and a source distribution to `dist/`, ready for `uv publish`

installing the wheel does not need basedpython. installing from the source
distribution does, to build it. uv finds the backend through the index named in the
source distribution's `pyproject.toml`. pip takes it from pypi. if the build needs a pre-release,
or runs on an architecture pypi has no wheel for, give pip the index, with
`--extra-index-url https://kotlinisland.github.io/basedpython/simple/` or
`PIP_EXTRA_INDEX_URL`

## starting from scratch

`by init` writes a project with this configuration:

```sh
by init my-library --lib
```

```text
my-library/pyproject.toml
my-library/.python-version
my-library/.gitignore
my-library/README.md
my-library/src/my_library/__init__.by
```

without `--lib`, it writes a `main.by` in place of the `__init__.by` and configures
the entry point, so `uv run by run` works immediately. a directory below `src/` that holds a
module is a package even without an `__init__.by` (see
[packages without `__init__.by`](features/packages.md))

the project has basedpython as a development dependency, so `uv run by` and `uv run buff` run the
version its `uv.lock` pins

the `.gitignore` covers `build/`, `dist/`, `.venv` and python's bytecode. one that is already in the
directory is left as it is

`by init` then runs `uv sync` in the new project. that creates a `.venv` with the
python `.python-version` names, and installs the project and basedpython into it. it needs the network
the first time, and downloads the python if it isn't installed. `by run` and
`by check` use that `.venv`, unless another environment is activated (see
[running on the right python](#running-on-the-right-python)). an existing `.venv` is
left as it is, and nothing is removed from a uv workspace's environment

`--no-sync` skips the environment. without `uv` on `PATH`, `by init` fails and writes
nothing. if the sync fails, the project is still written: fix what uv reported and run
`uv sync`

in a git repository, `by init` also asks whether to set up
[`by merge-driver`](cli-reference.md#by-merge-driver) for the project. pass
`--git-merge` or `--no-git-merge` to answer in a script. in an existing project,
`by init --git-merge` sets up the merge driver and writes nothing else

## what a build produces

`by build` writes the whole project to `build/` as python:

```text
src/app/main.by        ->  build/src/app/main.py
src/app/helper.py      ->  build/src/app/helper.py
src/app/settings.json  ->  build/src/app/settings.json
src/app/py.typed       ->  build/src/app/py.typed
templates/base.html    ->  build/templates/base.html
```

`.by` files are transpiled. every other file is copied unchanged to the same relative
path, so paths computed from `__file__` still work. start the program through
`build/_by_launch.py`, which puts the project's module roots on `sys.path` (see
[`by build`](cli-reference.md#by-build))

files a previous build wrote that the current one does not are deleted, so a renamed
module is no longer importable under its old name

a stub `a.byi` builds to `a.pyi`. it holds declarations only, without the lazy
imports, runtime checks and entry point code a transpiled module may have

### two sources, one module

`main.by` and `main.py` are both the module `main`, so a project with both does not
build. `by check` reports it as `shadowed-first-party-module`. rename one of them

## what a wheel carries

the wheel holds the transpiled python, the `.by` sources beside it, and a
`by.typed` marker in each top-level package:

```text
app/main.py
app/main.by
app/by.typed
```

the wheel ships the packages in the project's module roots, or in the project root when
no module root is configured, along with the
[namespace packages](features/packages.md#namespace-packages) declared there. a module
outside a package is not shipped. `by check` reports, and `uv build` refuses, a shipped
module that imports one, and a package that two roots provide (see
[a name a wheel installs differently](features/packages.md#a-name-a-wheel-installs-differently))

python imports the `.py`. the `.by` is read by basedpython projects that depend on this
one (see [depending on a basedpython library](#depending-on-a-basedpython-library))

stubs ship the same way: `app/api.byi` goes beside the `app/api.pyi` built from it.
basedpython projects read the `.byi`, and python type checkers read the `.pyi`

to ship python only:

```toml
[tool.basedpython.build]
sources = false
```

the `by.typed` marker is shipped either way, because it also declares which of the
project's dependencies are part of its interface (see
[declared dependencies](features/dependencies.md))

## what a build is checked against

`uv build` and `pip install` build a project in an environment made for the build, and `by` checks
the project there before packaging it. the project's `dependencies` are installed for the
build, so it needs no `.venv`:

```toml
[project]
dependencies = ["attrs"]
```

an error in a `.by` file the wheel ships fails the build. an error anywhere else, such as in a
`tests/` directory beside `src/`, does not, so the build doesn't need `pytest`. the build
says which files it did not build, and `by check` reports what is wrong in them

a shipped module can need a package that is not in `dependencies`: one from an optional
dependency, one with a marker that leaves it out on the python that runs the build, or a
stub package such as `types-pyyaml`. name it in `build-system.requires` too, so that the
build has it:

```toml
[project.optional-dependencies]
yaml = ["pyyaml"]

[build-system]
requires = ["basedpython", "pyyaml", "types-pyyaml"]
build-backend = "basedpython.build"
```

the project's `environment.python`, or its `.venv`, is used as well where there is one,
after the packages of the build. another environment that happens to be active is not used

### building without isolation

a build fails where one of the `dependencies` can't be installed for it, as when two
projects depend on each other, or when a package is on no index. install what the build
needs yourself, and build in that environment:

```sh
pip install basedpython "uv_build>=0.9,<10"
pip install --no-build-isolation .
```

with uv, name the projects in
[`no-build-isolation-package`](https://docs.astral.sh/uv/reference/settings/#no-build-isolation-package),
and make `basedpython` and `uv_build` dependencies of the workspace, or of a dependency
group. install them first:

```toml
[tool.uv]
no-build-isolation-package = ["app", "core"]
```

```sh
uv sync --no-install-workspace
uv sync --all-packages
```

where `app` imports `core`, `core` has to be installed before `app` is built. add
`uv sync --all-packages --no-install-package app` between the two

## choosing what goes in

`src.exclude` leaves files out of the project, so they are not checked, built or shipped:

```toml
[tool.basedpython.src]
exclude = ["scripts"]
```

`build.exclude` leaves out files that the build would copy, such as data files and `.py`
modules:

```toml
[tool.basedpython.build]
exclude = ["**/*.snapshot"]
```

a `.by` file that `build.exclude` matches is still transpiled. only its source is left out,
so use `src.exclude` to keep the module out

`build.include` copies only the files it matches, and `build.exclude` wins over it. every
`.by` file is still transpiled

ignore files such as `.gitignore` apply to `.by` and `.byi` files only. an ignored one
is not checked, built or shipped, and importing it is an error. any other ignored file
is still shipped, including a generated `.py`: list it in `build.exclude` to keep it out

caches, virtual environments, version control directories, `target` and the output
directory are excluded by default. negate a pattern in `src.exclude` to include one:

```toml
[tool.basedpython.src]
exclude = ["!dist"]
```

`.DS_Store` and `Thumbs.db`, which finder and windows explorer write into the
directories they show, are excluded the same way. neither the wheel nor the source
distribution holds one, whether or not an ignore file names it, unless a negation
takes it back:

```toml
[tool.basedpython.src]
exclude = ["!**/.DS_Store"]
```

other litter, an editor's backup or swap file say, is named in `build.exclude`:

```toml
[tool.basedpython.build]
exclude = ["**/*.swp"]
```

## runtime checks

the python in a wheel makes [runtime soundness checks](features/soundness.md) by default. to ship
without them:

```toml
[tool.basedpython.build]
soundness = "none"
```

## a wheel for each python

`uv build` produces one wheel, lowered to the oldest python the project supports.
`by build --wheels` builds one wheel per python version, each lowered to the version
it is tagged for, so newer pythons get newer syntax and fewer `typing_extensions`
dependencies:

```sh
by build --wheels
```

```text
building for 3.12, 3.13, 3.14

dist/lib9-0.3.0.tar.gz
dist/lib9-0.3.0-py312-none-any.whl
dist/lib9-0.3.0-py313-none-any.whl
dist/lib9-0.3.0-py314-none-any.whl
```

an installer picks the newest wheel the interpreter can use, so 3.15 takes the 3.14
wheel here

the versions run from the `requires-python` lower bound to the newest version `by`
supports. to build fewer:

```toml
[tool.basedpython.build]
wheel-versions = ["3.12", "3.14"]
```

`by build --wheels` needs `uv` on `PATH`. nothing is written to `dist/` unless every
wheel built. lowering flags such as `--soundness none` apply to every wheel

the build is refused when `dist/` holds another artifact of the same release that this
build does not produce, such as a wheel from an earlier `uv build`. `uv publish` would
upload it too, and installers would pick it over the tagged wheels. remove it and build
again

## a rust extension

a package can hold a module written in rust. put the crate in the project, and name it in
a [`[tool.maturin]`](https://www.maturin.rs/config) table:

```toml
[tool.maturin]
manifest-path = "native/Cargo.toml"
module-name = "app._native"
```

```text
native/Cargo.toml
native/src/lib.rs
src/app/__init__.by
src/app/_native.byi
```

`uv build` then compiles the crate with [maturin](https://www.maturin.rs), and the wheel
holds the module beside the transpiled python. the build needs a rust toolchain. it uses
the one on `PATH`, or installs one for the build where there is none

the wheel is for the python and the platform it was built on:

```text
app-1.0-cp314-cp314-macosx_11_0_arm64.whl
```

the python in it is lowered for that python version. a crate built against python's stable
abi gives a wheel for that version and every later one, such as `cp310-abi3`, so its
python is lowered to the oldest version the project supports

`by build --wheels` builds a wheel with each python version, or just one where a stable
abi wheel covers them all. they are all for the platform it runs on. to build for other
platforms, use a tool such as [cibuildwheel](https://cibuildwheel.pypa.io), which also makes
the linux wheels pypi accepts: `uv build` on linux tags a wheel `linux_x86_64`, which pypi
refuses

the other keys of `[tool.maturin]` work as maturin documents them, apart from these:

- `python-source` is ignored, as `by build` already knows where the packages are
- `include`, `exclude` and `python-packages` are refused. use
    [`[tool.basedpython.build]`](#choosing-what-goes-in) to choose what ships
- `pgo-command` and `pgo-dependency-group` are refused, as profile-guided optimization isn't
    supported
- `module-name` is required

a compiled `_native.abi3.so` left in the sources by `maturin develop` never ships. the
source distribution holds the crate instead, and is refused if the crate, or another crate
it depends on by path, is outside the project or excluded from it. a directory named `target`, `build`, `out` or `env` is
never part of a project, so don't give a rust module one of those names in a directory of
its own

don't rely on a `.cargo/config.toml` in the project. cargo runs outside the project, so most
of the file's settings don't apply, and a source distribution doesn't hold it. put them in
`Cargo.toml` or `build.rs`, or in a file that `[tool.maturin] config` names:

```toml
[tool.maturin]
config = ["native/release.toml"]
```

if the crate is at the root of the project, its `src/` holds rust, so tell `by` where the
packages are:

```toml
[tool.ty.environment]
root = ["."]
```

an editable install compiles the module into `build/`. `by build` refreshes the
basedpython sources and leaves the module alone, so install the project again after
changing the rust code

`by run` runs the sources, and doesn't use the module in `build/`. to run a program that
imports the module, keep a compiled copy of it in the package, such as
`src/app/_native.abi3.so`

## dependencies lowering adds

output for an older python can import names from `typing_extensions`, such as `Self` on
3.9. the build then adds the dependency to the wheel:

```text
Requires-Dist: typing-extensions>=4.14
```

the dependency is added only when the output needs it, and a project that already
depends on `typing_extensions` keeps its own constraint

## a version that lives in the source

declare the version as dynamic, and set the file to read `__version__` from:

```toml
[project]
dynamic = ["version"]

[tool.basedpython.build]
version-from = "src/app/__init__.by"
```

```by
__version__ = "1.4.0"
```

## depending on a basedpython library

a python project uses a basedpython library like any other python package

a basedpython project reads the `.by` sources in the wheel instead of the `.py` files,
because of the `by.typed` marker beside them. so it also sees declarations python
cannot express:

```by
extension FlowContent:
    def card(self) -> Div:
        return Div(self)

def load(path: str) -> Config raises ParseError:
    return Config.parse(read_text(path))
```

a python project sees that `load` returns a `Config`. a basedpython project also sees
that it raises `ParseError`, and that every `FlowContent` has `card`

the marker applies to its package and everything below it, like
[`py.typed`](https://peps.python.org/pep-0561/)

the marker also records whether the library was built with `lowering.compatibility`,
which lowers a `protocol` to a `typing.Protocol`. a dependent project reads the
library's protocols accordingly, whatever its own setting is

## editable installs

```sh
uv sync
```

installs the project so that it is imported from `build/`. run `by build` after each
edit to refresh it

the first `uv sync` builds the project before it installs a dependency group such as `dev`,
so a test that imports `pytest` is not built yet. importing it from `build/` raises an error
that says to run `by build`

an editable install provides the same packages as the project's wheel. tests, scripts
and modules at the top of the project root are in `build/` too, but they are not
importable through the install. `by check` resolves the same names when it checks
another project whose environment has the editable install

## a single-module project

a wheel needs at least one package. a project whose only module is a top-level `app.by`
is refused: move the module to `app/__init__.by`

## running on the right python

`by run` uses the first of these it finds:

1. the `--python` option
1. the project's `environment.python` setting. it is an error if that is not an
    environment
1. an activated virtual environment, a conda environment, or a `.venv` beside the
    project's `pyproject.toml`. it is an error if that has no interpreter in it
1. `$PYTHON`
1. `python3` on `PATH`

the check `by run` makes before running uses the same python, so it finds the packages
installed there. `by run` in a subdirectory of the project uses the same environment as
in the project root

a project that targets a newer python than the interpreter is refused before anything
runs:

```text
this project targets python 3.13, but the interpreter this would run on is 3.9
```
