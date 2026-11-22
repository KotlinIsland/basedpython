# Editable installs of a basedpython project

`basedpython.build` installs a project editable with a `.pth` file that names no directory. It runs
an import hook the install ships beside it, which imports from the project's build exactly what a
wheel of the project installs: the names its `_by_build.json` lists under `installs`, each from the
directories of the build listed for it. A project with such an install in its environment resolves
those names from the build, where the hook puts its entry on `sys.path`: right behind the
`site-packages` directory holding it.

## The packages a wheel installs

Only the listed names are read from the build. The build also holds the installed project's tests
and the modules at the top of its project root, which a wheel does not install.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/lib.pth`:

```text
import _by_editable_lib; _by_editable_lib.install("/lib/build")
```

`/.venv/<path-to-site-packages>/_by_editable_lib.py`:

```py
def install(tree: str) -> None: ...
```

`/lib/build/_by_build.json`:

```json
{"installs": {"lib": ["src"]}}
```

`/lib/build/src/lib/__init__.py`:

```py
VERSION: str = "1"
```

`/lib/build/helpers.py`:

```py
H: int = 1
```

`/lib/build/tests/test_lib.py`:

```py
```

`/src/main.py`:

```py
from lib import VERSION
import helpers  # error: [unresolved-import]
import tests.test_lib  # error: [unresolved-import]

reveal_type(VERSION)  # revealed: str
```

## A namespace package

A namespace package the installed project declares takes the portions every other entry of
`sys.path` holds along with its own.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/lib.pth`:

```text
import _by_editable_lib; _by_editable_lib.install("/lib/build")
```

`/.venv/<path-to-site-packages>/_by_editable_lib.py`:

```py
def install(tree: str) -> None: ...
```

`/lib/build/_by_build.json`:

```json
{"installs": {"acme": ["src"]}}
```

`/lib/build/src/acme/thing.py`:

```py
T: int = 1
```

`/.venv/<path-to-site-packages>/acme/other.py`:

```py
O: str = "other"
```

`/src/main.py`:

```py
from acme.thing import T
from acme.other import O

reveal_type(T)  # revealed: int
reveal_type(O)  # revealed: str
```

## Ahead of what a `.pth` appends

The hook puts its entry right behind `site-packages`, so a directory a `.pth` appends to `sys.path`
comes after it, whichever `.pth` python reads first.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/a.pth`:

```pth
/elsewhere
```

`/.venv/<path-to-site-packages>/lib.pth`:

```text
import _by_editable_lib; _by_editable_lib.install("/lib/build")
```

`/.venv/<path-to-site-packages>/_by_editable_lib.py`:

```py
def install(tree: str) -> None: ...
```

`/lib/build/_by_build.json`:

```json
{"installs": {"lib": ["src"]}}
```

`/lib/build/src/lib/__init__.py`:

```py
FROM: str = "build"
```

`/elsewhere/lib/__init__.py`:

```py
FROM: int = 0
```

`/src/main.py`:

```py
from lib import FROM

reveal_type(FROM)  # revealed: str
```

## A stub package

A stub package the installed project ships describes the package it is named for, as one in
`site-packages` does, though python imports nothing of it.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/lib.pth`:

```text
import _by_editable_lib; _by_editable_lib.install("/lib/build")
```

`/.venv/<path-to-site-packages>/_by_editable_lib.py`:

```py
def install(tree: str) -> None: ...
```

`/lib/build/_by_build.json`:

```json
{"installs": {"untyped-stubs": ["src"]}}
```

`/lib/build/src/untyped-stubs/__init__.pyi`:

```pyi
U: int
```

`/lib/build/src/other-stubs/__init__.pyi`:

```pyi
O: int
```

`/.venv/<path-to-site-packages>/untyped.py`:

```py
U: str = ""
```

`/.venv/<path-to-site-packages>/other.py`:

```py
O: str = ""
```

`/src/main.py`:

```py
from untyped import U
from other import O

reveal_type(U)  # revealed: int
reveal_type(O)  # revealed: str
```

## An install that imports nothing

The hook answers for nothing where its build's record cannot be read, or escapes the name in it, and
python runs nothing of an install whose hook module is not beside its `.pth`, nor of a hidden
`.pth`. One of another form is none the install writes: the build directory spelled as python writes
a string, a relative one, or a line ahead of the install's, past which python runs nothing of a
`.pth` where it fails.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/gone.pth`:

```text
import _by_editable_gone; _by_editable_gone.install("/gone/build")
```

`/.venv/<path-to-site-packages>/_by_editable_gone.py`:

```py
def install(tree: str) -> None: ...
```

`/gone/build/src/gone/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/unhooked.pth`:

```text
import _by_editable_unhooked; _by_editable_unhooked.install("/unhooked/build")
```

`/unhooked/build/_by_build.json`:

```json
{"installs": {"unhooked": ["src"]}}
```

`/unhooked/build/src/unhooked/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/quoted.pth`:

```text
import _by_editable_quoted; _by_editable_quoted.install('/quoted/build')
```

`/.venv/<path-to-site-packages>/_by_editable_quoted.py`:

```py
def install(tree: str) -> None: ...
```

`/quoted/build/_by_build.json`:

```json
{"installs": {"quoted": ["src"]}}
```

`/quoted/build/src/quoted/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/escaped.pth`:

```text
import _by_editable_escaped; _by_editable_escaped.install("/escaped/build")
```

`/.venv/<path-to-site-packages>/_by_editable_escaped.py`:

```py
def install(tree: str) -> None: ...
```

`/escaped/build/_by_build.json`:

```json
{"installs": {"\u0065scaped": ["src"]}}
```

`/escaped/build/src/escaped/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/.unseen.pth`:

```text
import _by_editable_unseen; _by_editable_unseen.install("/unseen/build")
```

`/.venv/<path-to-site-packages>/_by_editable_unseen.py`:

```py
def install(tree: str) -> None: ...
```

`/unseen/build/_by_build.json`:

```json
{"installs": {"unseen": ["src"]}}
```

`/unseen/build/src/unseen/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/relative.pth`:

```text
import _by_editable_relative; _by_editable_relative.install("relative/build")
```

`/.venv/<path-to-site-packages>/_by_editable_relative.py`:

```py
def install(tree: str) -> None: ...
```

`/relative/build/_by_build.json`:

```json
{"installs": {"relative": ["src"]}}
```

`/relative/build/src/relative/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/behind.pth`:

```text
import broken
import _by_editable_behind; _by_editable_behind.install("/behind/build")
```

`/.venv/<path-to-site-packages>/_by_editable_behind.py`:

```py
def install(tree: str) -> None: ...
```

`/behind/build/_by_build.json`:

```json
{"installs": {"behind": ["src"]}}
```

`/behind/build/src/behind/__init__.py`:

```py
```

`/src/main.py`:

```py
import gone  # error: [unresolved-import]
import unhooked  # error: [unresolved-import]
import quoted  # error: [unresolved-import]
import escaped  # error: [unresolved-import]
import unseen  # error: [unresolved-import]
import relative  # error: [unresolved-import]
import behind  # error: [unresolved-import]
```
