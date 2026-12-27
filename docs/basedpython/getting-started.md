# getting started

install `by`, write a `.by` file, and run it

## installation

basedpython is one command, `by`: the type checker, transpiler, linter and formatter. `basedpython` is
the same command under its full name

### with uv

[uv](https://docs.astral.sh/uv/) installs it into a project's environment, at the version
the project's `uv.lock` pins:

```sh
uv add --dev basedpython
```

an existing project without a `pyproject.toml` needs `uv init --bare` first

verify it works (with the environment activated first):

```sh
by --help
```

### globally

to install globally, you can use `uv tool`:

```sh
uv tool install basedpython
```

if `by` is not found, `uv tool update-shell` puts uv's tool directory on your `PATH`

to move to a newer release, run `uv tool upgrade basedpython`

if you don't use uv, each [github release](https://github.com/KotlinIsland/basedpython/releases)
has an installer that puts `by` and `basedpython` in `~/.local/bin`:

=== "macos and linux"

    ```sh
    curl -LsSf https://github.com/KotlinIsland/basedpython/releases/latest/download/basedpython-installer.sh | sh
    ```

=== "windows"

    ```powershell
    powershell -ExecutionPolicy ByPass -c "irm https://github.com/KotlinIsland/basedpython/releases/latest/download/basedpython-installer.ps1 | iex"
    ```

to move to a newer release, run the installer again

### pre-releases and other architectures

pypi has the stable releases, with wheels for 64-bit x86 and arm on linux, macos and windows.
basedpython's own package index has pre-releases, and also has linux
wheels for 32-bit arm and x86, ppc64le, s390x and riscv64, and windows wheels for 32-bit x86

to install the latest (pre)release:

```sh
uv add --dev basedpython --prerelease allow --upgrade-package basedpython --index basedpython=https://kotlinisland.github.io/basedpython/simple/
```

uv will record the index, you can add it manually in `pyproject.toml`:

```toml
[[tool.uv.index]]
name = "basedpython"
url = "https://kotlinisland.github.io/basedpython/simple/"
explicit = true

[tool.uv.sources]
basedpython = { index = "basedpython" }
```

with `explicit = true`, uv only resolves `basedpython` from that index

as a tool:

```sh
uv tool install basedpython --reinstall --prerelease allow --index basedpython=https://kotlinisland.github.io/basedpython/simple/
```

with pip:

```sh
pip install --upgrade --pre --extra-index-url https://kotlinisland.github.io/basedpython/simple/ basedpython
```

## your first file

basedpython source files use the `.by` extension. create `main.by`:

```by
message = "hello"
print(message)
```

run it directly:

```sh
by run main
```

`by run main` finds `main.by` in the current directory, transpiles it (and all
other `.by` files in the project), then executes it with your python interpreter

!!! note "module names and paths"

    the argument is what you would pass to `python -m`: `main`, or `pkg.main`
    for a module in a package. a path such as `./main.by` also works, and runs
    the file as a script

with an entry point configured, `by run` needs no argument:

```toml
[tool.basedpython.run]
main = "main"
```

that goes in the `[tool.basedpython]` section of `pyproject.toml`, or in a
`basedpython.toml` beside it, which holds the same options at the top level:

```toml
[run]
main = "main"
```

see [configuration](configuration.md) for everything that can go in there

## building

`by build` writes the project to `build/` as python:

```sh
by build
```

```text
/home/me/hello/main.by -> /home/me/hello/build/main.py
/home/me/hello/utils.by -> /home/me/hello/build/utils.py

build complete (2 files)
```

the build also copies every other file of the project to the same place: `.py`
modules, `py.typed`, data files the program reads

the generated `.py` files are ordinary python. run them with any python tool:

```sh
python build/main.py
pytest build/
mypy build/
```

to publish the project, build a wheel (see [packaging](packaging.md)):

```sh
uv build
```

## compiling

`by compile` writes the same tree with native extension modules beside the python, and python
imports those instead. the source needs no changes, and a function that cannot be compiled runs
interpreted:

```sh
by compile
```

see [native compilation](features/compilation.md)

## CI integration

```yaml
- name: Build
  run: uv run by build

- name: Test
  run: uv run pytest build/
```

## git hooks

[basedpython-prek](https://github.com/KotlinIsland/basedpython-prek) runs `buff check`,
`buff format` and `by check` as [prek](https://github.com/j178/prek) hooks:

```toml
# prek.toml
[[repos]]
repo = "https://github.com/KotlinIsland/basedpython-prek"
rev = "v0.0.9"
hooks = [
  { id = "buff-check", args = ["--fix"] },
  { id = "buff-format" },
  { id = "by-check" },
]
```

`rev` picks the basedpython version the hooks run. `by-check` checks the whole project against
the project's own environment, so its dependencies resolve as they do for `uv run by check`

## converting python to basedpython

`by transpile --reverse` rewrites python source as basedpython:

```sh
by transpile --reverse legacy.py
```

```py
from typing import Callable, Optional


class Node:
    children: list["Node"]

    def __eq__(self, other: object) -> bool:
        if other is self:
            return True
        return isinstance(other, Node) and other.children == self.children

    def find(self, key: str) -> Optional["Node"]: ...


on_visit: Callable[[Node], None]
```

comes back as:

```by
from typing import Optional


class Node:
    children: list[Node]

    def __eq__(self, other: object) -> bool:
        if other === self:
            return True
        return isinstance(other, Node) and other.children == self.children

    def find(self, key: str) -> Optional[Node]: ...


on_visit: (Node) -> None
```

- `is` became [`===`](features/identity-swap.md), because `is` in basedpython is a
    type test
- the quotes came off the [forward references](features/forward-references.md)
- `Callable[[Node], None]` became an [arrow type](features/callable.md), and the
    unused `Callable` import was removed
- the `isinstance` call and the `...` body are unchanged

point it at a directory to convert a whole tree in place, every `.py` to a
`.by`:

```sh
by transpile --reverse src/
```

a converted file transpiles back to an equivalent python program. a `.py` that already has a
different `.by` beside it is skipped, see [`by transpile`](cli-reference.md#by-transpile)

!!! warning "read the diff"

    not every construct is converted: `__init__` does not become
    [`init(...)`](features/init-method.md), and `Optional[T]` does not become
    `T?`. run `by check` on the result, and read
    [differences from python](features/differences-from-python.md) before you
    commit it

## transpiling a single file

`by transpile` reads a file (or stdin) and writes the transpiled python to stdout:

```sh
by transpile hello.by
echo 'a = b ?? 1' | by transpile
# → a = b if b is not None else 1
```

redirect the output to keep it: `by transpile hello.by > hello.py`. use `by build`
to transpile a whole project into `build/`

## forward references

a string in a basedpython annotation is a string-literal type, not a forward
reference. write the name itself, and the transpiler quotes it where python needs
the quotes:

```by
class Node:
    def next(self) -> Node | None: ...   # → def next(self) -> "Node | None": ...
```

the reference is left unquoted when the target is python 3.14 or later, which
evaluates annotations lazily (PEP 649), and in a file with
`from __future__ import annotations`. see
[forward references](features/forward-references.md)

## next

<div class="grid cards" markdown>

- :lucide-book-open:{ .lg .middle } **[the feature reference](features/index.md)**

    ______________________________________________________________________

    every piece of syntax basedpython adds, one page at a time

- :lucide-package:{ .lg .middle } **[framework support](frameworks/index.md)**

    ______________________________________________________________________

    what changes when pydantic, sqlalchemy, pytest or django is in the project

- :lucide-terminal:{ .lg .middle } **[`by` CLI reference](cli-reference.md)**

    ______________________________________________________________________

    the commands and flags of `by`

</div>
