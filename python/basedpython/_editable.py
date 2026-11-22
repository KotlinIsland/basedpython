"""The import hook of an editable install of a basedpython project.

An editable install has python import the project from the tree `by build` writes,
so a rebuild is all it takes for a change to be imported. That tree mirrors the
whole project: beside the packages a wheel of the project would install, it holds
its tests, its scripts, the modules at the top of the project root and the
launcher `by build` writes. A `.pth` naming its directories would put every one of
those on `sys.path`, behind every installed package, so an installed distribution's
`helpers` would be imported in place of the project's, and the project's `tests`
in place of nothing.

So the install puts one entry on `sys.path`, where its wheel would install the
project, right behind the directory holding this module, and claims that entry with
a finder that answers for exactly what a wheel of the project installs: the names
the tree's `_by_build.json` lists under `installs`, each from the directories of
the tree holding it. `by check` asks of a project packaged with `basedpython.build`
what python imports once such a wheel is installed, so the editable install imports
what the check read. A name nothing claims ahead of the entry is the project's; a
namespace package takes the project's portion along with every other.

The list is read when the finder is first asked about a name, and read again on
`importlib.invalidate_caches()`, so a package a rebuild adds is imported without
installing the project again.

This file is copied into the editable wheel, one copy per project, and is what
python runs as it starts, so it imports nothing beyond the standard library, and
nothing until it is asked.
"""

from __future__ import annotations

import os
import sys

TYPE_CHECKING = False
if TYPE_CHECKING:
    from collections.abc import Callable, Sequence
    from importlib.machinery import ModuleSpec
    from typing import Any

# the name of the entry that stands for a tree on `sys.path`, below the tree's own
# directory. the hook claiming it is ahead of every other, so it is this module's
# whatever is there
ENTRY_NAME = "__by_editable__"

# the record `by build` writes at the top of its tree
RECORD_NAME = "_by_build.json"

# what the copy of this module an editable install of the distribution `d` ships is
# named, `_by_editable_d`, so that two installs in one environment keep theirs apart
MODULE_PREFIX = "_by_editable_"

# the entries an install put on `sys.path`, each with the tree it stands for
_trees: dict[str, str] = {}


def pth_line(distribution: str, tree: str) -> str:
    """The line of the `.pth` that installs the project `distribution` editable
    from the build `tree`, an absolute path, which is all the `.pth` holds.

    `by check` reads a `.pth` of exactly this form, for the names the install
    answers and where from (`crates/ty_module_resolver/src/editable_hook.rs`), so the
    build directory is written in one spelling alone (`_literal`).
    """
    module = MODULE_PREFIX + distribution
    literal = _literal(tree)
    return f"import {module}; {module}.install({literal})\n"


def _literal(text: str) -> str:
    r"""`text` as a python string literal of ascii alone, as python before 3.13 reads a
    `.pth` in the locale's encoding: printable ascii stands for itself, but for a quote
    and a backslash, which a backslash escapes, and any other character is the `\U` and
    eight digits of its code point."""
    escaped = "".join(
        "\\" + character
        if character in '"\\'
        else character
        if " " <= character <= "~"
        else f"\\U{ord(character):08x}"
        for character in text
    )
    return f'"{escaped}"'


def install(tree: str) -> None:
    """Have python import what a wheel of the project would install from `tree`.

    Called by the `.pth` of the install, beside this module in the directory a wheel
    installs into.
    """
    entry = os.path.join(tree, ENTRY_NAME)
    _trees[entry] = tree
    if _path_hook not in sys.path_hooks:
        sys.path_hooks.insert(0, _path_hook)
    # what python found for the entry before there was a hook to claim it: nothing
    sys.path_importer_cache.pop(entry, None)
    if entry not in sys.path:
        sys.path.insert(_position(), entry)


def _position() -> int:
    """Where `sys.path` has what is right behind the directory holding this module."""
    here = os.path.dirname(__file__)
    if here in sys.path:
        return sys.path.index(here) + 1
    here = os.path.abspath(here)
    for index, directory in enumerate(sys.path):
        if os.path.abspath(directory) == here:
            return index + 1
    return len(sys.path)


def _path_hook(entry: str) -> EditableFinder:
    tree = _trees.get(entry)
    if tree is None:
        raise ImportError(entry)
    return EditableFinder(tree)


class EditableFinder:
    """The finder of the entry standing for one tree on `sys.path`."""

    def __init__(self, tree: str) -> None:
        self.tree = tree
        self._record: str | None = None
        self._installs: dict[str, list[str]] | None = None
        self._finders: dict[str, Any] = {}

    def find_spec(
        self, fullname: str, target: object | None = None
    ) -> ModuleSpec | None:
        # a submodule is found through the package holding it, whose `__path__` names
        # its directory of the tree, so only a top-level name is ever asked here
        record = self._read_record()
        # the record is parsed only once a name it could list is asked about: python
        # asks every entry of `sys.path` for `sitecustomize` as it starts, and parsing
        # the record then would cost every program the import of `json`
        if f'"{fullname}"' not in record:
            return None
        directories = self._read_installs(record).get(fullname)
        if not directories:
            return None
        portions: list[str] = []
        for directory in directories:
            finder = self._finder(directory)
            if finder is None:
                continue
            spec = finder.find_spec(fullname, target)
            if spec is None:
                continue
            if spec.loader is not None:
                return spec
            portions.extend(spec.submodule_search_locations or ())
        if not portions:
            return None
        # a portion of a namespace package, which python's path finder adds to the
        # portions every other entry of `sys.path` holds
        from importlib.machinery import ModuleSpec

        spec = ModuleSpec(fullname, None)
        spec.submodule_search_locations = portions
        return spec

    def iter_modules(self, prefix: str = "") -> list[tuple[str, bool]]:
        """The packages of the entry, as `pkgutil.iter_modules` lists those of a
        directory: no namespace package, which it lists of none."""
        names = sorted(self._read_installs(self._read_record()))
        return [
            (prefix + name, True)
            for name in names
            if name.isidentifier()
            and (spec := self.find_spec(name)) is not None
            and spec.loader is not None
        ]

    def invalidate_caches(self) -> None:
        self._record = None
        self._installs = None
        for finder in self._finders.values():
            invalidate = getattr(finder, "invalidate_caches", None)
            if invalidate is not None:
                invalidate()

    def _read_record(self) -> str:
        """The text of the tree's record, nothing for a tree that is gone or was
        never built: the install then imports nothing of the project."""
        if self._record is None:
            try:
                with open(
                    os.path.join(self.tree, RECORD_NAME), encoding="utf-8"
                ) as record:
                    self._record = record.read()
            except (OSError, ValueError):
                self._record = ""
        return self._record

    def _read_installs(self, record: str) -> dict[str, list[str]]:
        if self._installs is None:
            self._installs = _installs_of(record)
        return self._installs

    def _finder(self, directory: str) -> Any:
        """The finder python itself uses for the directory `directory` of the tree, from
        the other path hooks, `None` where there is no such directory yet."""
        finder = self._finders.get(directory)
        if finder is None:
            finder = _finder_of(self._path(directory), sys.path_hooks)
            if finder is not None:
                self._finders[directory] = finder
        return finder

    def _path(self, directory: str) -> str:
        return (
            self.tree
            if directory == "."
            else os.path.join(self.tree, *directory.split("/"))
        )


def _finder_of(path: str, hooks: Sequence[Callable[[str], Any]]) -> Any:
    for hook in hooks:
        if hook is _path_hook:
            continue
        try:
            return hook(path)
        except (ImportError, ValueError):
            # no directory of its kind, or no path at all
            continue
    return None


def _installs_of(record: str) -> dict[str, list[str]]:
    """What the record `record` lists under `installs`, nothing for one that is not
    what `by build` writes: the install then imports nothing of the project."""
    import json

    try:
        installs = json.loads(record, parse_constant=_refuse).get("installs", {})
    except (ValueError, AttributeError, RecursionError):
        return {}
    if not isinstance(installs, dict):
        return {}
    return {
        name: [directory for directory in directories if isinstance(directory, str)]
        for name, directories in installs.items()
        if isinstance(directories, list)
    }


def _refuse(constant: str) -> None:
    """`NaN` and the infinities, which python's own reading takes and JSON has none of."""
    raise ValueError(constant)
