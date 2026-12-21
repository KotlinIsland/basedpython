# getting started

install `by`, write a `.by` file, and run it. everything below takes about five
minutes

## installation

basedpython ships two executables: `by`, the type checker and transpiler, and `buff`, the linter
and formatter

!!! warning "pypi is behind"

    new releases are not reaching pypi for now, so the `basedpython` package there is older than
    the latest release. install from github, or from basedpython's own package index, to get it

### from github

each [github release](https://github.com/KotlinIsland/basedpython/releases) has an installer that
puts `by` and `buff` in `~/.local/bin`

on macos and linux:

```sh
curl -LsSf https://github.com/KotlinIsland/basedpython/releases/latest/download/basedpython-installer.sh | sh
```

on windows:

```powershell
powershell -ExecutionPolicy ByPass -c "irm https://github.com/KotlinIsland/basedpython/releases/latest/download/basedpython-installer.ps1 | iex"
```

verify it works:

```sh
by --help
```

### as a python package

the `basedpython` package installs the same two executables into a project's environment. it also
carries what python itself imports: the [build backend](packaging.md) and
[`basedpython.markers`](features/unused-return-value.md)

basedpython's package index lists the wheels of every github release. name it in the project's
`pyproject.toml`:

```toml
[[tool.uv.index]]
name = "basedpython"
url = "https://kotlinisland.github.io/basedpython/simple/"
explicit = true

[tool.uv.sources]
basedpython = { index = "basedpython" }
```

and add the package:

```sh
uv add --dev basedpython
```

uv takes `basedpython` from that index, and nothing else from it, for the project's dependencies
and its `build-system.requires` alike. a directory that has no `pyproject.toml` yet needs
`uv init --bare` first. the executables are in the project's environment, so run them through
`uv run`, or activate the environment

pip reads no index from `pyproject.toml`, so name it on the command line:

```sh
pip install --extra-index-url https://kotlinisland.github.io/basedpython/simple/ basedpython
```

the older release on pypi still installs with `uv add --dev basedpython` and no index. pypi caps
a project's size, so the releases that reach it from 0.0.10 on have wheels for 64-bit x86 and arm
alone (linux, macos and windows). on any other architecture, 32-bit arm or x86, ppc64le, s390x or
riscv64, pypi has only the sdist, and building `by` from it takes a rust toolchain, a lot of memory
and a long time, and fails on a 32-bit host, so use the index there

the rest of these docs write `by` on its own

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

!!! note "`by run` takes a module, not a path"

    the argument is what you would pass to `python -m`, so it is `main`, not
    `main.by` — and a nested entry point is `pkg.main`

naming the module every time gets old once a project has an entry point. configure one and `by run` alone is enough:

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
main.by -> build/main.py
utils.by -> build/utils.py

build complete (2 files)
```

that is the whole project, not only its `.by` files — a hand-written `.py`
module, a `py.typed`, a data file the program reads are all carried across to
the same place, so `build/` runs the way the source does

the generated `.py` files are ordinary python. run them with any python tool:

```sh
python build/main.py
pytest build/
mypy build/
```

to ship the project rather than run it, build a wheel — see
[packaging](packaging.md):

```sh
uv build
```

## compiling

`by compile` writes the same tree with native extension modules beside the python, and python
imports those instead. it takes no change to the source, and a function it cannot compile still
runs interpreted:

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

you don't have to start from an empty file. `by transpile --reverse` runs the
transpiler backwards, rewriting python source into the basedpython idiom it
would have lowered from:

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

the identity fast path became [`===`](features/identity-swap.md). the
`isinstance` call stays a call: basedpython's `x is Node` is a type test that
the value's static type can settle, and a python check is there to run
whatever the annotations say. the quotes came off the
[forward references](features/forward-references.md),
`Callable[[Node], None]` became an [arrow type](features/callable.md), and the
now-unused `Callable` import was pruned. the `: ...` body stayed: it is a body
the method is entitled to, and only in a stub does dropping it leave a
[declaration](features/empty-declarations.md) that says the same thing

point it at a directory to convert a whole tree in place, every `.py` to a
`.by`:

```sh
by transpile --reverse src/
```

each reverse transform mirrors a forward one, so a converted file transpiles
back to the program you started with

!!! warning "read the diff"

    reversing converts the constructs that have a reverse transform and leaves
    the rest alone — `__init__` does not become
    [`init(...)`](features/init-method.md), `Optional[T]` does not become `T?`.
    it is a head start, not a port. run `by check` on the result, and read
    [differences from python](features/differences-from-python.md) before you
    commit it

## low-level: single file transpilation

`by transpile` is the low-level command for single-file transforms. it reads a
file (or stdin) and writes the transpiled python to stdout:

```sh
by transpile hello.by
echo 'a = b ?? 1' | by transpile
# → a = b if b is not None else 1
```

output goes to stdout - redirect it to a file if you want to keep it
(`by transpile hello.by > hello.py`). use `by build` to transpile a whole
project into `build/`

## forward references

basedpython has no manual forward-reference syntax — a string in an
annotation is a string-literal type, not a deferred name. so when a class
refers to itself before its definition finishes, the transpiler quotes the
reference for you:

```by
class Node:
    def next(self) -> Node: ...   # → def next(self) -> "Node": ...
```

quoting only happens when it's needed. on python 3.14+ annotations are
evaluated lazily (PEP 649), and if you target an older runtime but want
every annotation deferred anyway you can opt into a blanket
`from __future__ import annotations` — in either case the reference is left
as-is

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

    every command and flag, including the ones inherited from `ty`

- :lucide-arrow-right-left:{ .lg .middle } **[how transpilation works](development/how-transpilation-works.md)**

    ______________________________________________________________________

    what happens between the `.by` file and the python that runs

</div>
