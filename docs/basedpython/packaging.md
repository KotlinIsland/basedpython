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

the backend comes from basedpython's package index (see
[installing basedpython as a python package](getting-started.md#as-a-python-package)), which
`uv build` reads for `requires` as well

and build it:

```sh
uv build
```

that produces a wheel and a source distribution in `dist/`, publishable with
`uv publish` and installable by anyone, whether or not they have ever heard of
basedpython

the wheel needs nothing of basedpython to install. building the source
distribution needs the backend: uv finds it through the index the source
distribution's `pyproject.toml` names, and pip when it is given the index, with
`--extra-index-url https://kotlinisland.github.io/basedpython/simple/` or
`PIP_EXTRA_INDEX_URL`

## starting from scratch

`by init` writes a project already shaped this way:

```sh
by init my-library --lib
```

```text
my-library/pyproject.toml
my-library/.python-version
my-library/README.md
my-library/src/my_library/__init__.by
```

leave off `--lib` and you get a `main.by` in place of the `__init__.by`, and a
configured entry point, so `by run` works immediately. below `src/`, a directory
holding a module is a package without an `__init__.by` (see
[packages without `__init__.by`](features/packages.md))

it then runs `uv sync` in the new project, which creates its `.venv` on the python
`.python-version` names, fetching that python if it isn't installed, and installs the
project into it, so the first `by init` needs the network. that `.venv` is the
environment `by run` and `by check` use, unless an activated one comes first (see
[running on the right python](#running-on-the-right-python)). the sync only adds:
a `.venv` that is already in the directory is left as it is, and in a uv workspace
nothing the workspace's environment holds is removed

`--no-sync` leaves the environment out. without `uv` on `PATH`, `by init` writes
nothing and says so. a sync that fails leaves the project written, and `uv sync`
finishes it once what uv reported is fixed

in a git repository, `by init` also asks whether to set up git's merges of the
project with [`by merge-driver`](cli-reference.md#by-merge-driver); `--git-merge`
and `--no-git-merge` answer for a script. `by init --git-merge` in a project that
is already there sets that up and writes nothing else

## what a build produces

`by build` writes the project to `build/` as python. that is the whole project,
not only its `.by` files:

```text
src/app/main.by        ->  build/src/app/main.py
src/app/helper.py      ->  build/src/app/helper.py
src/app/settings.json  ->  build/src/app/settings.json
src/app/py.typed       ->  build/src/app/py.typed
templates/base.html    ->  build/templates/base.html
```

a `.by` file is transpiled; everything else is carried across unchanged, to the
same place, so a path a module works out from its `__file__` leads where it does in
the project. the module roots stay directories, so the program is started through
`build/_by_launch.py`, which gives it them on `sys.path` as `by run` does (see
[`by build`](cli-reference.md#by-build))

`build/` is a mirror, not a pile: what a previous build wrote and this one did not
is deleted, so a module you renamed does not go on being importable

a stub stays a stub. `a.byi` builds to `a.pyi`, never to `a.py`, and it holds
declarations only: a `.pyi` is read by a type checker and never run, so nothing
that exists for running — a deferred import, the `main` entry point, a runtime
check, a registration — is written into it

### two sources, one module

`main.by` and a hand-written `main.py` are both the module `main`, and a build
that quietly picked one would disagree with what python imports. so it says so:

```text
`main.by` and `main.py` both build to `main.py` — they are the same module, so
one of them has to be renamed
```

## what a wheel carries

the wheel holds the transpiled python, the `.by` sources beside it, and a
`by.typed` marker in each top-level package:

```text
app/main.py
app/main.by
app/by.typed
```

the wheel holds the packages of the packaging roots alone, the module roots the
project declares, or the project root where it declares none, and the
[namespace packages](features/packages.md#namespace-packages) the project declares
there: a module outside a package is not shipped, and an import of one from a module the wheel ships, or a
package two roots provide, is reported by `by check` and refused by `uv build`
(see [a name a wheel installs differently](features/packages.md#a-name-a-wheel-installs-differently))

python only ever imports the `.py`. the `.by` is there for the next basedpython
project along — see [depending on a basedpython
library](#depending-on-a-basedpython-library)

a stub ships the same way: `app/api.byi` goes out beside the `app/api.pyi` built
from it, and under the marker the `.byi` is the stub a basedpython project reads,
as the `.by` is the source. a python type checker reads the `.pyi`

to ship python only:

```toml
[tool.basedpython.build]
sources = false
```

the marker still goes out either way. without the sources there is no `.by` for a
consumer to prefer, but the marker's contents are what declare which of this
project's dependencies are part of its interface — see
[declared dependencies](features/dependencies.md)

## choosing what goes in

`build.exclude` keeps files out, `build.include` narrows to a subset, and
exclusions win over inclusions:

```toml
[tool.basedpython.build]
exclude = ["tests", "**/*.snapshot"]
```

`src.exclude` already bounds the build — a file the project excludes from itself
is not part of what it ships — so `build.exclude` is for the things that belong
in the project but not in the artifact

a basedpython source or stub an ignore file hides, a `.gitignore` in a git
repository among them, is no part of the project, as for `by check`: it is not
built, and neither the wheel nor the source distribution holds it. an import of one
is reported by `by check` and refused. any other file goes in whatever an ignore
file says, so a generated `.py` a `.gitignore` names is shipped, and `build.exclude`
is what keeps one out

caches, virtual environments, version-control directories, `target`, and the
output directory itself are excluded to begin with — by `src.exclude`, so a negation
there takes them back for the build too:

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

## a wheel for each python

one wheel, lowered to the oldest python the project supports, runs everywhere —
and that is what `uv build` produces. it also means a reader on 3.13 gets code
written around 3.9's limits, and a `typing_extensions` dependency they have no
use for

`by build --wheels` builds one wheel per version instead, each lowered to the
python it is tagged for:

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

an installer picks the best wheel each interpreter can use, and a python with no
wheel of its own takes the newest one below it — so 3.15 takes the 3.14 wheel,
and nothing is left uncovered

the versions come from `requires-python`, up to the newest this release can emit
for. to ship fewer:

```toml
[tool.basedpython.build]
wheel-versions = ["3.12", "3.14"]
```

`uv` does the packaging, called once per version; `by` runs the loop and checks
the result. nothing reaches `dist/` unless the whole set built, because a release
missing one of its wheels hands that interpreter an older one without saying so

the lowering flags apply to the whole release. `by build --wheels --soundness none` settles that once and every wheel in the set is lowered with it, so the
artifacts of one release are lowered alike rather than each wheel answering for
itself

`dist/` itself is checked too, since that is where a release is published *from*.
an artifact of this release that this build did not produce — an untagged wheel
from an earlier `uv build`, or a version no longer built — is refused, because
`uv publish` takes the directory as it finds it and an untagged wheel outranks
every wheel that is tagged. remove them and build again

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

Building for an older python can put a name in the output that only
`typing_extensions` has there — `Self` on 3.9, say. The project never asked for
it, so it cannot have declared it, and a wheel that shipped without it would
install cleanly and fail on the first import. The build reports what it reached
for and the wheel declares it:

```text
Requires-Dist: typing-extensions>=4.12
```

Only when lowering actually needed it. The same project built for a python that
has the name in its own `typing` gets no such dependency. A project that already
names the distribution keeps its own constraint

## a version that lives in the source

declare it dynamic and say where to read it from:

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

a python project depends on a basedpython library the way it depends on any
other. nothing about the dependency is unusual: it is python in the wheel

a *basedpython* project gets more. the `.by` sources travel with the wheel, and
the `by.typed` marker beside them says they are the authoritative surface — so
the declarations that have no python spelling survive the trip:

```by
extension FlowContent:
    def card(self) -> Div:
        return Div(self)

def load(path: str) -> Config raises ParseError:
    return Config.parse(read_text(path))
```

a consumer reading only the transpiled python sees `load` returning a `Config`.
a consumer reading the `.by` sees that it raises, and that `card` is available
on every `FlowContent`

the marker is per package, and inherited by everything under it. it is the same
bargain [`py.typed`](https://peps.python.org/pep-0561/) strikes for inline
annotations: the package declares its own sources authoritative, rather than a
checker guessing

the marker also records how the library was lowered. a library built with
`lowering.compatibility` ships its `protocol`s as `typing.Protocol`s, and a
project depending on it reads them that way, whatever that project sets for
itself

## editable installs

```sh
uv sync
```

installs the project pointing at `build/` — `by build`'s own output directory, so
a plain `by build` is what refreshes an editable install. run it after editing, the same way any compiled language
rebuilds before its changes are visible, a package the build adds included

an editable install imports what a wheel of the project installs, where the wheel
installs it: the packages of its packaging roots and the namespace packages it
declares there, among the installed packages, each from `build/`. that is what
`by check` asks of an installed project (see
[a name a wheel installs differently](features/packages.md#a-name-a-wheel-installs-differently)).
the rest of `build/` mirrors the project too, its tests, its scripts and the modules
at the top of the project root, but none of it is something an install of the
project imports, so none of it is importable through one: a top-level `helpers.py`
of the project is not the `helpers` of the environment, any more than it is once
the wheel is installed. the install's `.pth` runs an import hook it ships beside it,
which reads what to import from the build, rather than naming directories of it.
`by check` of another project with the install in its environment reads the same
`.pth` and resolves the same names from `build/`, where the hook finds them

## a single-module project

a wheel needs at least one importable package. a project whose only module is
`app.by` at the top level has nothing to package, and the build says so — move
it to `app/__init__.by` and it builds

## running on the right python

`by run` uses the project environment — the same one `by check` resolves imports
against, resolved the same way:

1. `by run --python`, for one run
1. the `environment.python` the project configures — and if that names something
    that is not an environment, `by run` refuses it, the way `by check` does
1. an activated virtual environment, a conda environment, or a `.venv` beside the
    project's `pyproject.toml`
1. `$PYTHON`
1. `python3` on `PATH`

the check `by run` makes first is against the same python: a package only the
interpreter `--python` or `$PYTHON` names has installed is found by the check as it
is by the run, rather than reported as an unresolved import because the project's
own environment lacks it

all of it relative to the project, not to where the command was run: `by run` in a
subdirectory is still this project, uses the project's `.venv`, and builds the
project's modules

a project that targets a newer python than the interpreter can run is reported
before anything executes:

```text
this project targets python 3.13, but the interpreter this would run on is 3.9
```
