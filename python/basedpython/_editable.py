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

# the entries an install put on `sys.path`, each with the tree it stands for
_trees: dict[str, str] = {}


def install(tree: str) -> None:
    """Have python import what a wheel of the project would install from `tree`.

    Called by the `.pth` of the install, beside this module in the directory a wheel
    installs into.
    """
    entry = os.path.join(tree, ENTRY_NAME)
    _trees[entry] = tree
    if _path_hook not in sys.path_hooks:
        sys.path_hooks.insert(0, _path_hook)
    if entry in sys.path:
        return
    here = os.path.dirname(os.path.abspath(__file__))
    position = next(
        (
            index + 1
            for index, directory in enumerate(sys.path)
            if os.path.abspath(directory) == here
        ),
        len(sys.path),
    )
    sys.path.insert(position, entry)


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
            finder = self._finder(os.path.join(self.tree, *directory.split("/")))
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
            except OSError:
                self._record = ""
        return self._record

    def _read_installs(self, record: str) -> dict[str, list[str]]:
        if self._installs is None:
            self._installs = _installs_of(record)
        return self._installs

    def _finder(self, directory: str) -> Any:
        """The finder python itself uses for `directory`, from the other path hooks."""
        if directory not in self._finders:
            self._finders[directory] = _finder_of(directory, sys.path_hooks)
        return self._finders[directory]


def _finder_of(directory: str, hooks: Sequence[Callable[[str], Any]]) -> Any:
    for hook in hooks:
        if hook is _path_hook:
            continue
        try:
            return hook(directory)
        except ImportError:
            continue
    return None


def _installs_of(record: str) -> dict[str, list[str]]:
    """What the record `record` lists under `installs`."""
    import json

    try:
        installs = json.loads(record).get("installs", {})
    except (ValueError, AttributeError):
        return {}
    if not isinstance(installs, dict):
        return {}
    return {
        name: [directory for directory in directories if isinstance(directory, str)]
        for name, directories in installs.items()
        if isinstance(name, str) and isinstance(directories, list)
    }
