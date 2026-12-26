"""The PEP 517 build backend for basedpython projects.

    [build-system]
    requires = ["basedpython"]
    build-backend = "basedpython.build"

A basedpython project is python once it is built, so this backend does the one
thing that makes it so — run `by build`, which transpiles the `.by` sources and
carries everything else the packages hold across unchanged — and then hands the
resulting tree to `uv_build` to package. Splitting it there is deliberate: everything above the
transpile (core metadata, RECORD, wheel tags, entry points, editable installs) is
ordinary python packaging with nothing basedpython about it, and a backend that
reimplemented it would only be a second place for it to be subtly wrong.

The wheel is plain python: the transpiled `.py` for python to import, the `.by`
sources beside them, and a `by.typed` marker saying the `.by` are the
authoritative surface. A python consumer sees a python library; a basedpython
consumer sees the declarations that have no python spelling.

A project with a `[tool.maturin]` table has a rust extension, so its tree is handed to
`maturin` instead, which compiles the crate the table names and packages the module with
the rest, as a wheel for one platform.

The source distribution keeps the `.by` untranspiled — it is the source — and is
written here rather than delegated, because no python backend knows that a `.by`
file is a source file.
"""

from __future__ import annotations

import base64
import hashlib
import importlib.metadata
import io
import json
import os
import re
import shutil
import subprocess
import sys
import sysconfig
import tarfile
import tempfile
import zipfile
from contextlib import contextmanager, suppress
from pathlib import Path, PurePosixPath
from typing import TYPE_CHECKING, Any

from . import _editable

if TYPE_CHECKING:
    from collections.abc import Generator, Iterable, Mapping, Sequence

# the backend `uv_build` version this was written against. it is requested at
# build time rather than depended on outright: `by check` and `by run` are the
# overwhelming majority of what this distribution is used for, and neither of
# them packages anything
UV_BUILD_REQUIREMENT = "uv_build>=0.9,<10"

# the `maturin` a project with a rust extension is packaged with
MATURIN_REQUIREMENT = "maturin>=1.15,<2"

# the config setting that asks for a wheel lowered to one python rather than to
# the floor of what the project supports
TARGET_VERSION_SETTING = "python-version"

# where `build_editable` stages the project. it is `by build`'s own default
# output directory on purpose: an editable install points python at this tree, so
# a plain `by build` is what refreshes an editable install. the two have to be
# renamed together — an install left pointing at a directory `by build` no longer
# writes goes stale with nothing said about it
EDITABLE_STAGING_DIRECTORY = "build"

# lists the files of an extension module `build_editable` compiled into its tree, one path a
# line, relative to the tree and `/`-separated. `by build` reads it from the tree it writes, by
# this name (`crates/by_stage/src/staging.rs`): it neither deletes those files nor puts another
# build of the module beside them
COMPILED_EXTENSION_RECORD = ".by-extension"


class BuildError(Exception):
    """A build that cannot proceed, reported without a traceback into it."""


# ── PEP 517 / PEP 660 hooks ──────────────────────────────────────────────────


def get_requires_for_build_wheel(
    config_settings: Mapping[str, Any] | None = None,
) -> list[str]:
    project_root = Path.cwd()
    return _packaging_requirements(project_root) + _checking_requirements(project_root)


def get_requires_for_build_sdist(
    config_settings: Mapping[str, Any] | None = None,
) -> list[str]:
    # a source distribution compiles nothing, so it needs no `maturin`, nor the rust
    # toolchain `maturin` reads a project's metadata with
    return [UV_BUILD_REQUIREMENT, *_checking_requirements(Path.cwd())]


def get_requires_for_build_editable(
    config_settings: Mapping[str, Any] | None = None,
) -> list[str]:
    project_root = Path.cwd()
    return _packaging_requirements(project_root) + _checking_requirements(project_root)


def prepare_metadata_for_build_wheel(
    metadata_directory: str,
    config_settings: Mapping[str, Any] | None = None,
) -> str:
    packager = _packager(Path.cwd(), config_settings)
    with packager.staged() as staging:
        return packager.run(
            "prepare_metadata_for_build_wheel", staging, metadata_directory
        )


def prepare_metadata_for_build_editable(
    metadata_directory: str,
    config_settings: Mapping[str, Any] | None = None,
) -> str:
    packager = _packager(Path.cwd(), config_settings, editable=True)
    with packager.staged() as staging:
        return packager.run(
            "prepare_metadata_for_build_editable", staging, metadata_directory
        )


def build_wheel(
    wheel_directory: str,
    config_settings: Mapping[str, Any] | None = None,
    metadata_directory: str | None = None,
) -> str:
    packager = _packager(Path.cwd(), config_settings)
    with packager.staged() as staging:
        built = packager.run("build_wheel", staging, wheel_directory)
        try:
            packager.verify(Path(wheel_directory) / built, staging)
        except BuildError:
            (Path(wheel_directory) / built).unlink()
            raise
    return packager.tagged(Path(wheel_directory) / built)


def build_editable(
    wheel_directory: str,
    config_settings: Mapping[str, Any] | None = None,
    metadata_directory: str | None = None,
) -> str:
    # an editable install is a pointer at a directory, so the directory has to
    # outlive the build. it is the same one `by build` writes, which is what
    # makes the install editable at all: transpiled python is what gets imported,
    # and re-running the build is what updates it. the tree mirrors the whole
    # project, so the install does not put its directories on `sys.path`: it
    # imports from it what a wheel of the project installs, where the wheel
    # installs it (see `_editable.py`). the editable wheel itself, all but that,
    # is packaged from a tree laid out as a wheel installs the project
    tree = Path.cwd() / EDITABLE_STAGING_DIRECTORY
    packager = _packager(Path.cwd(), config_settings, editable=True)
    arguments = ["build", "--out", str(tree), *_packaging_arguments()]
    if packager.lowered_for:
        arguments += ["--min-version", packager.lowered_for]
    with _restored_on_failure(tree, _recorded_compiled(tree)):
        if not packager.compiles:
            # a module compiled for an extension the project no longer has would be
            # imported before a python module of its name
            _discard_compiled(tree)
        _run_by(*arguments)
        with packager.staged(editable_tree=tree) as staging:
            editable = packager.run("build_editable", staging, wheel_directory)
    _point_at_tree(Path(wheel_directory) / editable, tree)
    # an editable wheel is a pointer, but it is still selected on its tag, so it
    # is tagged for the python it was lowered for like any other
    return packager.tagged(Path(wheel_directory) / editable)


def _point_at_tree(wheel: Path, tree: Path) -> None:
    """Have the editable `wheel` import the project from `tree`, which `by build`
    wrote: its `.pth` runs the import hook it ships beside it, one module per
    project, so that two editable installs in one environment keep theirs apart."""
    entries = _read_wheel(wheel)
    pointers = [
        entry for entry in entries if "/" not in entry and entry.endswith(".pth")
    ]
    if len(pointers) != 1:
        raise BuildError(
            "the editable wheel does not hold exactly one `.pth` to point at the build"
        )
    name = _normalized_name(_read_project_metadata(Path.cwd())["name"])
    hook, pth = _editable_files(name, tree)
    info, _ = entries[pointers[0]]
    entries[pointers[0]] = (info, pth)
    hook_entry = f"{_editable.MODULE_PREFIX}{name}.py"
    if hook_entry in entries:
        raise BuildError(f"the editable wheel already holds a `{hook_entry}`")
    hook_info = zipfile.ZipInfo(hook_entry, date_time=info.date_time)
    hook_info.external_attr = info.external_attr
    hook_info.compress_type = zipfile.ZIP_DEFLATED
    entries[hook_entry] = (hook_info, hook)
    record_entry = _dist_info_entry(entries, "RECORD")
    record_info, recorded = entries[record_entry]
    recorded = _rerecord(recorded, pointers[0], pth)
    recorded = _record_added(recorded, hook_entry, hook)
    entries[record_entry] = (record_info, recorded)
    _write_wheel(wheel, entries)


def _editable_files(name: str, tree: Path) -> tuple[bytes, bytes]:
    """The import hook an editable install of the project `name` ships, and the
    `.pth` that runs it for `tree`."""
    hook = Path(_editable.__file__).read_bytes()
    pth = _editable.pth_line(name, str(tree.resolve()))
    return hook, pth.encode("utf-8")


def build_sdist(
    sdist_directory: str,
    config_settings: Mapping[str, Any] | None = None,
) -> str:
    project_root = Path.cwd()
    metadata = _read_project_metadata(project_root)
    name = _normalized_name(metadata["name"])
    version = metadata["version"]
    directory_name = f"{name}-{version}"

    with tempfile.TemporaryDirectory() as scratch:
        staging = Path(scratch) / "build"
        # one build answers both halves of a source distribution: what the
        # project is made of, and — through the metadata the wheel would carry —
        # what to say about it
        built = _stage(staging)
        _write_staged_pyproject(staging, built, _uv_build_tables(built))
        metadata_directory = Path(scratch) / "metadata"
        metadata_directory.mkdir()
        dist_info = _delegate(
            _uv_build(),
            "prepare_metadata_for_build_wheel",
            staging,
            str(metadata_directory),
            None,
        )
        pkg_info = (metadata_directory / dist_info / "METADATA").read_bytes()
        sources = [
            source for source in built.sources if (project_root / source).is_file()
        ]
        maturin = _maturin_table(_read_document(project_root))
        if maturin is not None:
            prebuilt = _prebuilt_extensions(maturin, built)
            _say_left_out(prebuilt.values())
            sources = [source for source in sources if source not in prebuilt.values()]
            _check_crate_is_carried(project_root, maturin, sources)

        sdist = Path(sdist_directory)
        sdist.mkdir(parents=True, exist_ok=True)
        target = sdist / f"{directory_name}.tar.gz"
        with tarfile.open(target, "w:gz", format=tarfile.PAX_FORMAT) as archive:
            for source in sources:
                archive.add(
                    project_root / source,
                    arcname=f"{directory_name}/{source}",
                    recursive=False,
                )
            info = tarfile.TarInfo(f"{directory_name}/PKG-INFO")
            info.size = len(pkg_info)
            archive.addfile(info, io.BytesIO(pkg_info))

    return target.name


# ── staging ──────────────────────────────────────────────────────────────────


def _target_version(config_settings: Mapping[str, Any] | None) -> str | None:
    """The python this wheel is being lowered for, if one was asked for.

    Without it the build targets what the project declares it supports, which is
    the wheel that runs everywhere. With it, the wheel is for one python and is
    tagged so that only that python — or the next one up with no wheel of its own
    — will choose it.
    """
    if not config_settings:
        return None
    target = config_settings.get(TARGET_VERSION_SETTING)
    if target is None:
        return None
    target = str(target).strip()
    if not re.fullmatch(r"3\.\d+", target):
        raise BuildError(
            f"`{TARGET_VERSION_SETTING}` has to be a python version like `3.12`, not `{target}`"
        )
    return target


class Staged:
    """What a build read, what it produced, and what the result needs to run."""

    __slots__ = ("laid_out", "namespace_packages", "packages", "requires", "sources")

    def __init__(
        self,
        sources: list[str],
        packages: list[str],
        requires: list[str] | None = None,
        namespace_packages: list[str] | None = None,
        laid_out: dict[str, str] | None = None,
    ) -> None:
        self.sources = sources
        # each path of the staged tree laid out from a project file, `/`-separated, and that
        # file, relative to the project root
        self.laid_out = laid_out or {}
        # the regular packages at the top of the tree, and the namespace packages the project
        # declares there, which python assembles from every directory of their name
        self.packages = packages
        self.namespace_packages = namespace_packages or []
        self.requires = requires or []


def _stage(staging: Path, python_version: str | None = None) -> Staged:
    """Build the project into `staging`, and report what came of it.

    Which files the project is made of, and which packages it builds into, are
    both the build's answers rather than this backend's. Reading a staged tree
    back to guess at them would be a second answer to keep in step — and it would
    guess wrong, since a directory in the output is not necessarily something the
    project ships.
    """
    # a wheel installs every module root's packages into one directory, and the tree it is
    # packaged from is laid out the same way
    arguments = [
        "build",
        "--out",
        str(staging),
        "--print-manifest",
        "--layout",
        "wheel",
        *_packaging_arguments(),
    ]
    if python_version:
        arguments += ["--min-version", python_version]

    sources: list[str] = []
    packages: list[str] = []
    namespace_packages: list[str] = []
    requires: list[str] = []
    laid_out: dict[str, str] = {}
    for line in _run_by(*arguments).splitlines():
        kind, _, value = line.strip().partition(" ")
        if kind == "input":
            sources.append(value)
        elif kind == "laid-out":
            placed = json.loads(value)
            laid_out[placed["destination"]] = placed["source"]
        elif kind == "package":
            packages.append(value)
        elif kind == "namespace-package":
            namespace_packages.append(value)
        elif kind == "requires":
            requires.append(value)
    return Staged(
        sorted(set(sources)),
        sorted(set(packages)),
        sorted(set(requires)),
        sorted(set(namespace_packages)),
        laid_out,
    )


def _write_staged_pyproject(
    staging: Path, built: Staged, packaging: Mapping[str, Any]
) -> None:
    """Describe the staged tree to the backend that packages it.

    The project's own `pyproject.toml` names *this* backend — handing it back
    would build the project again, forever. So the staged tree gets one
    describing what it actually is: plain python, packages at the top level, and
    a version that is settled rather than dynamic, and `packaging`, the tables
    naming the backend and configuring it. The files that metadata names
    are carried in beside it (see `_named_files`).
    """
    project_root = Path.cwd()
    metadata = _read_project_metadata(project_root)
    if not built.packages and not built.namespace_packages:
        raise BuildError(
            "this project has no package to build a wheel from — a wheel needs at "
            "least one importable package, so a top-level module like `app.by` has "
            "to become `app/__init__.by`"
        )

    metadata["dependencies"] = _merged_dependencies(metadata, built.requires)
    carried = _named_files(project_root, metadata, built)
    if "license-files" in metadata:
        # the patterns resolved once, against what the build read, so that the backend packaging
        # the staged tree matches exactly those files rather than what it holds of its own
        metadata["license-files"] = sorted(
            spelling for spelling, _ in carried.license_files
        )

    document = {"project": metadata, **packaging}
    (staging / "pyproject.toml").write_text(_toml(document), encoding="utf-8")
    _carry(staging, project_root, carried, built)


def _uv_build_tables(built: Staged) -> dict[str, Any]:
    """The tables of a staged `pyproject.toml` that have `uv_build` package it."""
    backend: dict[str, Any] = {
        # the staged tree *is* the module root: `by build` already
        # resolved the project's layout, so `src/pkg` arrives as `pkg`
        "module-root": "",
        "module-name": _shipped_packages(built),
    }
    if built.namespace_packages:
        # `uv_build` refuses a module without an `__init__.py` unless told the
        # project ships namespace packages, and then ships each named directory
        # whole, initializer or not
        backend["namespace"] = True
    return {
        "build-system": {
            "requires": [UV_BUILD_REQUIREMENT],
            "build-backend": "uv_build",
        },
        "tool": {"uv": {"build-backend": backend}},
    }


def _shipped_packages(built: Staged) -> list[str]:
    return sorted([*built.packages, *built.namespace_packages])


class NamedFiles:
    """The files the `[project]` table names, each under the spelling the staged
    tree carries it at, with the file the build read that it is."""

    __slots__ = ("license_files", "named")

    def __init__(
        self, named: list[tuple[str, str]], license_files: list[tuple[str, str]]
    ) -> None:
        # the readme, and a `license = { file = ... }`
        self.named = named
        # what `license-files` matches
        self.license_files = license_files

    def all(self) -> list[tuple[str, str]]:
        return [*self.named, *self.license_files]


def _named_files(
    project_root: Path, metadata: Mapping[str, Any], built: Staged
) -> NamedFiles:
    """The readme and license files `metadata` names, of the files the build read.

    The backend packaging the staged tree reads them from there, at the paths
    the metadata gives, relative to the project root. The build lays out only
    the packages and modules a wheel installs, and these sit beside them. Only
    files the build read are named: they are what the source distribution holds,
    so the wheel built from it names the same files.

    A path is matched to the file the build read that it is, on disk, rather
    than by its spelling, as the backend reading it through the file system
    would: `readme.md` names `README.md` where the file system says they are
    one file. A `license-files` pattern is matched to the spellings of the files
    the build read, as `uv_build` matches the files it walks (see
    `_license_pattern`), and must match one at least.
    """
    sources = [source.replace("\\", "/") for source in built.sources]
    by_spelling = set(sources)
    identities: dict[tuple[int, int], str] | None = None

    def read(path: str) -> str | None:
        """The file the build read that `path` is, if it is one."""
        nonlocal identities
        spelled = PurePosixPath(path)
        if spelled.is_absolute() or ".." in spelled.parts:
            return None
        normalized = spelled.as_posix()
        if normalized in by_spelling:
            return normalized
        try:
            named = os.stat(project_root / normalized)
        except OSError:
            return None
        if identities is None:
            identities = {}
            for source in sources:
                with suppress(OSError):
                    found = os.stat(project_root / source)
                    identities[found.st_dev, found.st_ino] = source
        return identities.get((named.st_dev, named.st_ino))

    named: list[tuple[str, str]] = []
    readme = metadata.get("readme")
    readme_file = readme.get("file") if isinstance(readme, dict) else readme
    # a `license` string is an SPDX expression rather than a file
    license_table = metadata.get("license")
    license_file = (
        license_table.get("file") if isinstance(license_table, dict) else None
    )
    for path in (readme_file, license_file):
        if isinstance(path, str) and (source := read(path)) is not None:
            named.append((PurePosixPath(path).as_posix(), source))

    license_files: list[tuple[str, str]] = []
    if "license-files" in metadata:
        patterns = metadata["license-files"]
        if not isinstance(patterns, list) or not all(
            isinstance(pattern, str) for pattern in patterns
        ):
            raise BuildError("`license-files` has to be a list of glob patterns")
        matched: set[str] = set()
        for pattern in patterns:
            regex = _license_pattern(pattern)
            matches = [source for source in sources if regex.fullmatch(source)]
            if not matches:
                raise BuildError(
                    f"`license-files` glob `{pattern}` matches no file the build read"
                )
            matched.update(matches)
        for source in sorted(matched):
            if not _LITERAL_LICENSE_PATH.fullmatch(source) or any(
                part.startswith("..") for part in source.split("/")
            ):
                raise BuildError(
                    f"`license-files` matches `{source}`, which a PEP 639 glob cannot "
                    "name on its own: rename it to letters, digits, `_`, `-` and `.`"
                )
            license_files.append((source, source))
    return NamedFiles(named, license_files)


# the characters a PEP 639 glob names a file with, which `uv_build` accepts
_LITERAL_LICENSE_PATH = re.compile(r"[A-Za-z0-9_.\-/]+")


def _license_pattern(pattern: str) -> re.Pattern[str]:
    """The `/`-separated paths a `license-files` glob matches, as a regex.

    This is PEP 639's portable glob, as `uv_build` parses and matches it:
    letters, digits, `_`, `-`, `.` and `/` stand for themselves, `*` matches
    within a path segment and `?` one character of one, `[...]` one of the
    letters, digits, `_`, `-` and `.` it holds (`a-z` a range), and `**` any
    number of whole segments where it is one itself, and as `*` elsewhere.
    There is no escape, a segment can't begin `..`, and the match is case
    sensitive.
    """

    def invalid(why: str) -> BuildError:
        return BuildError(f"`license-files` glob `{pattern}` is not valid: {why}")

    if pattern.startswith("/"):
        raise invalid("a glob is relative to the project root")
    if any(segment.startswith("..") for segment in pattern.split("/")):
        raise invalid("a glob can't climb out of the project with `..`")
    regex = ""
    index = 0
    while index < len(pattern):
        char = pattern[index]
        if char == "*":
            rest = pattern[index:]
            stars = len(rest) - len(rest.lstrip("*"))
            if stars > 2:
                raise invalid("more than two `*` in a row")
            if stars == 2:
                after = index + 2
                if after < len(pattern) and pattern[after] != "/":
                    raise invalid("`**` has to be followed by `/` or end the glob")
                whole = index == 0 or pattern[index - 1] == "/"
                if whole and after == len(pattern):
                    regex += ".*"
                elif whole:
                    # `**/`: no segment, or any number of them
                    regex += "(?:.*/)?"
                    after += 1
                else:
                    regex += "[^/]*"
                index = after
                continue
            regex += "[^/]*"
        elif char == "?":
            regex += "[^/]"
        elif char == "[":
            close = pattern.find("]", index + 1)
            if close == -1:
                raise invalid("a `[` has no `]` to close it")
            members = pattern[index + 1 : close]
            if not members or not re.fullmatch(r"[A-Za-z0-9_.\-]+", members):
                raise invalid(
                    "a `[...]` holds letters, digits, `_`, `-` and `.`, at least one"
                )
            regex += "[" + members.replace(".", "\\.") + "]"
            index = close
        elif re.fullmatch(r"[A-Za-z0-9_.\-/]", char):
            regex += re.escape(char)
        else:
            raise invalid(f"`{char}` is no character a PEP 639 glob holds")
        index += 1
    return re.compile(regex)


def _carry(
    staging: Path, project_root: Path, carried: NamedFiles, built: Staged
) -> None:
    """Copy the named files `carried` into `staging`, where the backend packaging
    it reads them.

    A named file landing where the staged tree already holds a file is refused,
    rather than carried over it: the wheel would ship the one in place of the
    other. It is no collision where the file there was laid out from the same file
    of the project.
    """
    copied: dict[tuple[int, int], str] = {}
    for spelling, source in carried.all():
        target = staging / spelling
        if target.exists():
            there = os.stat(target)
            if copied.get((there.st_dev, there.st_ino)) == source:
                continue
            laid_out = built.laid_out.get(spelling)
            if laid_out is not None and os.path.samefile(
                project_root / laid_out, project_root / source
            ):
                continue
            if laid_out is not None:
                held = f"the build laid out `{laid_out}`"
            elif spelling == "pyproject.toml":
                held = "this backend writes the staged `pyproject.toml`"
            else:
                held = "the build writes a file of its own"
            raise BuildError(
                f"`[project]` names `{source}`, which would be carried into the tree the "
                f"wheel is packaged from at `{spelling}`, where {held} — rename or move one "
                "of them"
            )
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(project_root / source, target)
        there = os.stat(target)
        copied[there.st_dev, there.st_ino] = source


# ── tagging a wheel for the python it was lowered for ────────────────────────


def _retag(wheel: Path, python_version: str) -> str:
    """Re-tag `wheel` for one python, and return its new name.

    A wheel's tag is what an installer selects on. Left as `py3-none-any`, every
    wheel of a release looks equally good and the first one found wins — so a
    3.13 user could be handed code lowered for 3.9, with a `typing_extensions`
    dependency they have no use for. Tagged `py313-none-any`, that same user gets
    the wheel built for them, and a python with no wheel of its own falls back to
    the newest one below it.

    The backend that built it has no option for this, so the tag is rewritten
    here: in the archive's `WHEEL`, in the `RECORD` line that carries that file's
    hash, and in the file name itself.
    """
    tag = _python_tag(python_version)
    entries = _read_wheel(wheel)

    wheel_metadata = _dist_info_entry(entries, "WHEEL")
    metadata_info, metadata = entries[wheel_metadata]
    entries[wheel_metadata] = (metadata_info, _replace_tag(metadata, tag))

    record = _dist_info_entry(entries, "RECORD")
    record_info, recorded = entries[record]
    entries[record] = (
        record_info,
        _rerecord(recorded, wheel_metadata, entries[wheel_metadata][1]),
    )

    renamed = wheel.with_name(_retagged_name(wheel.name, tag))
    _write_wheel(renamed, entries)
    if renamed != wheel:
        wheel.unlink()
    return renamed.name


def _python_tag(python_version: str) -> str:
    return "py" + python_version.replace(".", "")


def _retagged_name(name: str, tag: str) -> str:
    """`thing-1.0-py3-none-any.whl` under a new python tag.

    The three tag fields are the last three before the extension, whatever the
    name and version in front of them contain.
    """
    stem, _, extension = name.rpartition(".")
    parts = stem.split("-")
    if len(parts) < 4:
        raise BuildError(f"`{name}` is not a wheel name this can re-tag")
    parts[-3] = tag
    return "-".join(parts) + "." + extension


def _read_wheel(wheel: Path) -> dict[str, tuple[zipfile.ZipInfo, bytes]]:
    with zipfile.ZipFile(wheel) as archive:
        return {
            info.filename: (info, archive.read(info)) for info in archive.infolist()
        }


def _write_wheel(
    wheel: Path, entries: Mapping[str, tuple[zipfile.ZipInfo, bytes]]
) -> None:
    """Write the entries back, each as it arrived but for what changed.

    The original `ZipInfo` is reused rather than rebuilt, because it carries what
    a wheel means by it: the mode, and so whether a file in `.data/scripts/` is
    still executable once installed. Building a fresh one silently made every
    entry `0o644`.
    """
    with zipfile.ZipFile(wheel, "w", zipfile.ZIP_DEFLATED) as archive:
        for info, payload in entries.values():
            archive.writestr(info, payload)


def _dist_info_entry(
    entries: Mapping[str, tuple[zipfile.ZipInfo, bytes]], name: str
) -> str:
    matches = [
        entry
        for entry in entries
        if entry.endswith(f".dist-info/{name}") and entry.count("/") == 1
    ]
    if len(matches) != 1:
        raise BuildError(f"the wheel does not hold exactly one `{name}` to rewrite")
    return matches[0]


def _replace_tag(wheel_metadata: bytes, tag: str) -> bytes:
    """Rewrite every `Tag:` line to name `tag`.

    A pure-python wheel carries one; rewriting all of them means a wheel that
    somehow carried several is either re-tagged wholly or not at all.
    """
    lines = wheel_metadata.decode("utf-8").splitlines(keepends=True)
    rewritten = []
    seen = False
    for line in lines:
        if line.startswith("Tag:"):
            seen = True
            _, _, rest = line.partition(":")
            fields = rest.strip().split("-")
            fields[0] = tag
            rewritten.append("Tag: " + "-".join(fields) + "\n")
        else:
            rewritten.append(line)
    if not seen:
        raise BuildError("the wheel's `WHEEL` has no `Tag:` to rewrite")
    return "".join(rewritten).encode("utf-8")


def _rerecord(record: bytes, path: str, payload: bytes) -> bytes:
    """Restate `path`'s hash and size in `RECORD`.

    `RECORD` is what an installer verifies the archive against, so a file
    rewritten without it is a wheel that reports itself as corrupt.
    """
    digest = base64.urlsafe_b64encode(hashlib.sha256(payload).digest()).rstrip(b"=")
    line = f"{path},sha256={digest.decode('ascii')},{len(payload)}\n"

    rewritten = []
    seen = False
    for existing in record.decode("utf-8").splitlines(keepends=True):
        if existing.split(",")[0] == path:
            seen = True
            rewritten.append(line)
        else:
            rewritten.append(existing)
    if not seen:
        raise BuildError(f"`RECORD` does not mention `{path}`")
    return "".join(rewritten).encode("utf-8")


def _record_added(record: bytes, path: str, payload: bytes) -> bytes:
    """`RECORD` with a line for `path`, a file added to the wheel, which an
    installer verifies like any other."""
    digest = base64.urlsafe_b64encode(hashlib.sha256(payload).digest()).rstrip(b"=")
    line = f"{path},sha256={digest.decode('ascii')},{len(payload)}\n"
    lines = record.decode("utf-8").splitlines(keepends=True)
    if any(existing.split(",")[0] == path for existing in lines):
        raise BuildError(f"`RECORD` already mentions `{path}`")
    if lines and not lines[-1].endswith("\n"):
        lines[-1] += "\n"
    return ("".join([line, *lines])).encode("utf-8")


# ── delegation ───────────────────────────────────────────────────────────────


class _UvBuildPackager:
    """Packages a project that is all python, as a wheel for every platform."""

    # whether packaging the project compiles an extension module
    compiles = False

    def __init__(self, target: str | None) -> None:
        # the python the wheel is lowered for and tagged with, or `None` for the
        # floor of what the project supports
        self.lowered_for = target

    @contextmanager
    def staged(self, editable_tree: Path | None = None) -> Generator[Path, None, None]:
        """The project, built as python, in a directory that lasts for one hook."""
        with tempfile.TemporaryDirectory() as directory:
            staging = Path(directory) / "build"
            built = _stage(staging, self.lowered_for)
            _write_staged_pyproject(staging, built, _uv_build_tables(built))
            yield staging

    def run(self, hook_name: str, staging: Path, out_directory: str) -> str:
        # the settings are this backend's, not the one it delegates to: `uv_build`
        # supports none of its own and warns about every one it is handed
        return _delegate(_uv_build(), hook_name, staging, out_directory, None)

    def verify(self, wheel: Path, staging: Path) -> None:
        """Nothing to ask of a wheel `uv_build` made."""

    def tagged(self, wheel: Path) -> str:
        """`wheel`, tagged for the python it was lowered for, by its new name."""
        if self.lowered_for is None:
            return wheel.name
        return _retag(wheel, self.lowered_for)


class _MaturinPackager:
    """Packages a project with a rust extension through `maturin`, as a wheel for
    one platform.

    `maturin` settles the wheel's tag, from the interpreter it builds for and the
    features of the crate, and the `.by` sources are lowered to go with it. So it
    is asked for the tag first, which compiles nothing. A wheel for one python,
    `cp314-cp314-<platform>`, is lowered for that python. Any other, an `abi3` one
    or one tagged for its platform alone, installs on more than one, and is
    lowered for the floor of what the project supports, or, where the tag names no
    python, for the one the `python-version` setting does.

    An `editable` wheel points at a tree that each python with such an install imports
    from, and that a plain `by build` writes, so that tree is lowered for the floor
    whatever the tag.
    """

    compiles = True

    def __init__(
        self,
        project_root: Path,
        table: Mapping[str, Any],
        target: str | None,
        settings: Mapping[str, Any] | None,
        editable: bool = False,
    ) -> None:
        self.project_root = project_root
        self.table = table
        self.settings = {
            key: value
            for key, value in (settings or {}).items()
            if key != TARGET_VERSION_SETTING
        }
        self.tag = self._ask_tag()
        python, abi, _ = self.tag
        # whether the python field is this backend's to write, the tag naming none
        self.retags = target is not None and python == "py3"
        tagged_for = re.fullmatch(r"cp3(\d+)", python)
        if self.retags:
            self.lowered_for = target
        elif tagged_for is not None and abi.startswith("cp3"):
            self.lowered_for = f"3.{tagged_for[1]}"
        else:
            self.lowered_for = None
        if target is not None and self.lowered_for != target:
            advice = (
                "one wheel serves every python from that one on, so leave "
                f"`{TARGET_VERSION_SETTING}` out"
                if self.lowered_for is None
                else "run the build with the python the wheel is for, as "
                "`uv build --python` does"
            )
            raise BuildError(
                f"`{TARGET_VERSION_SETTING}` asks for a wheel for python {target}, and the "
                f"extension is compiled for `{'-'.join(self.tag)}` — {advice}"
            )
        if editable:
            self.lowered_for = target

    def _ask_tag(self) -> tuple[str, str, str]:
        """The tag of the wheel `maturin` makes of the project, as the metadata it
        writes without compiling anything says it."""
        metadata = _read_project_metadata(self.project_root)
        package = str(self.table["module-name"]).split(".")[0]
        with tempfile.TemporaryDirectory() as directory:
            probe = Path(directory) / "probe"
            (probe / package).mkdir(parents=True)
            (probe / package / "__init__.py").touch()
            document = {
                "project": {
                    key: metadata[key]
                    for key in ("name", "version", "requires-python")
                    if key in metadata
                },
                # where the module goes in the wheel has no part in its tag, and a
                # layout can refuse the package the probe stands in for the project with
                **_maturin_tables(
                    self.project_root,
                    {k: v for k, v in self.table.items() if k != "extension-layout"},
                    [package],
                    ".",
                ),
            }
            (probe / "pyproject.toml").write_text(_toml(document), encoding="utf-8")
            _carry_toolchain(self.project_root, probe)
            out = Path(directory) / "metadata"
            dist_info = self.run("prepare_metadata_for_build_wheel", probe, str(out))
            wheel = (out / dist_info / "WHEEL").read_text(encoding="utf-8")
        tags = [
            line.partition(":")[2].strip().split("-")
            for line in wheel.splitlines()
            if line.startswith("Tag:")
        ]
        if not tags or len({(tag[0], tag[1]) for tag in tags}) != 1:
            raise BuildError(
                "`maturin` names no one python and abi for the wheel, so there is no "
                f"python to lower the project for: {['-'.join(tag) for tag in tags]}"
            )
        python, abi, platform = tags[0]
        return python, abi, platform

    @contextmanager
    def staged(self, editable_tree: Path | None = None) -> Generator[Path, None, None]:
        """The project, built as python, in a directory that lasts for one hook,
        for `maturin` to package with the extension it compiles.

        With an `editable_tree`, the build an editable install imports from, the
        extension is compiled into that tree."""
        with tempfile.TemporaryDirectory() as directory:
            staging = Path(directory) / "build"
            built = _stage(staging, self.lowered_for)
            prebuilt = _prebuilt_extensions(self.table, built)
            for destination in prebuilt:
                (staging / destination).unlink()
            _say_left_out(prebuilt.values())
            _carry_toolchain(self.project_root, staging)

            def configure(packages: list[str], source: str) -> None:
                tables = _maturin_tables(
                    self.project_root, self.table, packages, source
                )
                _write_staged_pyproject(staging, built, tables)

            packages = _shipped_packages(built)
            if editable_tree is None:
                configure(packages, ".")
                yield staging
                return
            holding = self._package_directory(editable_tree)
            if holding is None:
                configure(packages, ".")
            else:
                # the wheel is a pointer at the tree, which holds the packages
                configure([], str(holding.resolve()))
            with self._compiling_into(editable_tree, holding):
                yield staging

    def _package_directory(self, tree: Path) -> Path | None:
        """The directory of the mirror `tree` that python imports the package
        holding the extension from, or `None` for a module of no package, which the
        editable wheel holds itself."""
        module = str(self.table["module-name"])
        package = module.split(".", maxsplit=1)[0]
        record = json.loads((tree / _editable.RECORD_NAME).read_text(encoding="utf-8"))
        holding = [
            tree / directory for directory in record["installs"].get(package, [])
        ]
        if "." not in module and (
            not holding or self.table.get("extension-layout") == "top-level"
        ):
            return None
        if not holding:
            raise BuildError(
                f"`[tool.maturin] module-name` is `{module}`, and the project installs "
                f"no package `{package}` to hold it"
            )
        parent = module.rpartition(".")[0].replace(".", "/")
        return next((path for path in holding if (path / parent).is_dir()), holding[0])

    def _compiled(self, holding: Path) -> list[Path]:
        """Each build of the extension module in `holding`, the directory of a tree
        python imports its package from."""
        return [
            path
            for directory in _extension_directories(self.table)
            if (holding / directory).is_dir()
            for path in sorted((holding / directory).iterdir())
            if path.is_file()
            and _is_extension_artifact(path.relative_to(holding).as_posix(), self.table)
        ]

    @contextmanager
    def _compiling_into(
        self, tree: Path, holding: Path | None
    ) -> Generator[None, None, None]:
        """Have the module compiled below `holding`, a directory of `tree`, or outside
        the tree where there is none, with no other build of it there: neither one an earlier install compiled, nor one the
        project keeps in its sources, which `by build` carried across.

        A build that fails leaves the tree as it was, for the install that imports
        from it. One that succeeds keeps the module an install for another python
        compiled."""
        earlier = {path: _File(path) for path in _recorded_compiled(tree)}

        def built() -> set[Path]:
            if holding is None:
                return set()
            # the package of a module `cffi` or `uniffi` binds holds python `maturin` writes
            generated = holding / _extension_directories(self.table)[-1]
            beside = generated.iterdir() if generated.is_dir() else ()
            return {
                *self._compiled(holding),
                *(path for path in beside if path.is_file()),
            }

        before = {*earlier, *(self._compiled(holding) if holding is not None else ())}
        with _restored_on_failure(tree, before):
            for path in before:
                path.unlink()
            kept = built()
            try:
                yield
            except BaseException:
                for path in built() - kept:
                    path.unlink()
                raise
            compiled = sorted(built() - kept)
            for path, file in earlier.items():
                if path not in compiled and _is_beside(path, compiled):
                    file.restore()
                    compiled.append(path)
            record = tree / COMPILED_EXTENSION_RECORD
            lines = [f"{path.relative_to(tree).as_posix()}\n" for path in compiled]
            if lines:
                record.write_text("".join(lines), encoding="utf-8")
            elif record.is_file():
                record.unlink()

    def run(self, hook_name: str, staging: Path, out_directory: str) -> str:
        return _delegate(
            _maturin(), hook_name, staging, out_directory, self.settings or None
        )

    def verify(self, wheel: Path, staging: Path) -> None:
        """Refuse a `wheel` that is not the one `staging` was laid out for: tagged
        for another python than it was lowered for, or without one of its files."""
        python, abi, _ = wheel.name.rpartition(".")[0].split("-")[-3:]
        if (python, abi) != self.tag[:2]:
            raise BuildError(
                f"`maturin` said the wheel would be tagged `{'-'.join(self.tag)}`, and "
                f"built `{wheel.name}`, which the project was not lowered for"
            )
        with zipfile.ZipFile(wheel) as archive:
            held = set(archive.namelist())
        tables = _parse_toml((staging / "pyproject.toml").read_bytes())
        for package in tables["tool"]["maturin"]["python-packages"]:
            for path in sorted((staging / package).rglob("*")):
                name = path.relative_to(staging).as_posix()
                if path.is_file() and name not in held:
                    raise BuildError(
                        f"`maturin` left `{name}` out of the wheel: it leaves out what an "
                        "`.ignore` file names, and any file named as a build of the "
                        "extension is"
                    )

    def tagged(self, wheel: Path) -> str:
        if self.retags and self.lowered_for is not None:
            return _retag(wheel, self.lowered_for)
        return wheel.name


def _packager(
    project_root: Path,
    config_settings: Mapping[str, Any] | None,
    editable: bool = False,
) -> _UvBuildPackager | _MaturinPackager:
    """What packages the project: `maturin` for one with a `[tool.maturin]` table,
    and `uv_build` for any other."""
    target = _target_version(config_settings)
    table = _maturin_table(_read_document(project_root))
    if table is None:
        return _UvBuildPackager(target)
    return _MaturinPackager(project_root, table, target, config_settings, editable)


def _uv_build() -> Any:
    try:
        import uv_build
    except ImportError as error:  # pragma: no cover - only without build isolation
        raise _missing_backend(UV_BUILD_REQUIREMENT) from error
    return uv_build


def _maturin() -> Any:
    try:
        import maturin
    except ImportError as error:  # pragma: no cover - only without build isolation
        raise _missing_backend(MATURIN_REQUIREMENT) from error
    return maturin


def _missing_backend(requirement: str) -> BuildError:
    return BuildError(
        f"packaging a basedpython project needs `{requirement}`, which "
        "is normally installed into the build environment automatically. it is "
        "missing, which usually means the build was run with isolation disabled"
    )


def _delegate(
    backend: Any,
    hook_name: str,
    staging: Path,
    out_directory: str,
    config_settings: Mapping[str, Any] | None,
) -> str:
    hook = getattr(backend, hook_name)
    out = os.path.abspath(out_directory)
    Path(out).mkdir(parents=True, exist_ok=True)
    previous = Path.cwd()
    os.chdir(staging)
    try:
        with _scripts_on_path():
            return hook(out, config_settings)
    finally:
        os.chdir(previous)


@contextmanager
def _scripts_on_path() -> Generator[None, None, None]:
    """Make this environment's console scripts findable by name.

    `uv_build` shells out to a `uv-build` executable it finds on `PATH`. A
    frontend is supposed to put the build environment's scripts there, and they
    all do — but the cost of not relying on it is one line.
    """
    scripts = sysconfig.get_path("scripts")
    previous = os.environ.get("PATH", "")
    os.environ["PATH"] = os.pathsep.join(filter(None, (scripts, previous)))
    try:
        yield
    finally:
        os.environ["PATH"] = previous


def _packaging_requirements(project_root: Path) -> list[str]:
    """What packaging the project into a wheel needs installed."""
    table = _maturin_table(_read_document(project_root))
    if table is None:
        return [UV_BUILD_REQUIREMENT]
    requirements = [MATURIN_REQUIREMENT, *_rust_requirement()]
    if table.get("bindings") == "cffi":
        requirements.append("cffi")
    return requirements


def _checking_requirements(project_root: Path) -> list[str]:
    """What checking the project needs installed: the dependencies it declares, which its
    modules import and whose types decide how they are lowered.

    One on an extra of the project itself stands for what that extra lists, as the build
    can't need its own result."""
    project = _read_document(project_root).get("project", {})
    if not isinstance(project, dict):
        raise BuildError("`project` in `pyproject.toml` is not a table")
    name = project.get("name", "")
    if not isinstance(name, str):
        raise BuildError("`project.name` in `pyproject.toml` is not a string")
    extras = project.get("optional-dependencies", {})
    if not isinstance(extras, dict):
        raise BuildError(
            "`project.optional-dependencies` in `pyproject.toml` is not a table"
        )
    return _without_itself(
        _normalized_name(name),
        _requirement_list(project.get("dependencies", []), "project.dependencies"),
        {
            _normalized_name(extra): _requirement_list(
                listed, f"project.optional-dependencies.{extra}"
            )
            for extra, listed in extras.items()
        },
    )


def _requirement_list(value: object, key: str) -> list[str]:
    """`value`, what `pyproject.toml` has at `key`, which is to be a list of requirements."""
    if not isinstance(value, list) or not all(isinstance(item, str) for item in value):
        raise BuildError(f"`{key}` in `pyproject.toml` is not a list of strings")
    return value


def _without_itself(
    own: str,
    requirements: Sequence[str],
    extras: Mapping[str, Sequence[str]],
    within: frozenset[str] = frozenset(),
) -> list[str]:
    """`requirements` with each one on `own`, the project they are of, replaced by what the
    `extras` it names list. `within` is the extras being replaced, one of which can name
    another that names it back."""
    needed: list[str] = []
    for requirement in requirements:
        if _requirement_name(requirement) != own:
            needed.append(requirement)
            continue
        reference, marker = _split_marker(requirement)
        named = re.match(r"[^\[@]*\[([^\]]*)\]", reference)
        for extra in named[1].split(",") if named else ():
            extra = _normalized_name(extra.strip())
            if extra in within:
                continue
            listed = _without_itself(
                own, extras.get(extra, ()), extras, within | {extra}
            )
            needed += [_with_marker(item, marker) for item in listed]
    return needed


def _split_marker(requirement: str) -> tuple[str, str]:
    """A requirement without its environment marker, and the marker, empty where it has none.

    A url can hold a `;` of its own, so the one that ends a url follows a space."""
    direct = re.match(r"[^;@]*@", requirement)
    parts = re.split(r"\s;" if direct else ";", requirement, maxsplit=1)
    return parts[0].strip(), parts[1].strip() if len(parts) > 1 else ""


def _with_marker(requirement: str, marker: str) -> str:
    """`requirement`, needed only where `marker` holds too."""
    if not marker:
        return requirement
    reference, own = _split_marker(requirement)
    return f"{reference} ; {f'({own}) and ({marker})' if own else marker}"


def _rust_requirement() -> list[str]:
    """What `maturin` installs a rust toolchain with where there is none, asked for
    as `maturin`'s own `get_requires_for_build_wheel` does."""
    declined = os.environ.get("MATURIN_NO_INSTALL_RUST", "").strip().lower()
    if declined not in {"", "0", "false", "no", "off"} or shutil.which("cargo"):
        return []
    return ["puccinialin"]


# ── a rust extension ─────────────────────────────────────────────────────────

# the keys of `[tool.maturin]` that say which python files a wheel holds, which
# is `by build`'s to say
_CONTENTS_KEYS = ("exclude", "include", "python-packages")

# the keys that have `maturin` run a command of the project, which it does where it is
# run, a directory holding none of the project's own files
_PROFILING_KEYS = ("pgo-command", "pgo-dependency-group")


def _maturin_table(document: Mapping[str, Any]) -> dict[str, Any] | None:
    """The `[tool.maturin]` table of a project with a rust extension."""
    table = document.get("tool", {}).get("maturin")
    if table is None:
        return None
    if "module-name" not in table:
        raise BuildError(
            "`[tool.maturin]` has no `module-name` — name the module the crate "
            'compiles to, as in `module-name = "package._native"`'
        )
    for key in _CONTENTS_KEYS:
        if key in table:
            raise BuildError(
                f"`[tool.maturin] {key}` has no effect on a basedpython project: a wheel "
                "holds what `by build` lays out, which `include` and `exclude` of "
                "`[tool.basedpython.build]` choose"
            )
    for key in _PROFILING_KEYS:
        if key in table:
            raise BuildError(
                f"`[tool.maturin] {key}` is not supported: a basedpython project can't be "
                "built with profile-guided optimization"
            )
    return dict(table)


def _maturin_tables(
    project_root: Path, table: Mapping[str, Any], packages: list[str], source: str
) -> dict[str, Any]:
    """The tables of a staged `pyproject.toml` that have `maturin` package it: the
    project's own `table`, reading `packages` from the directory `source`.

    `maturin` runs in the staged tree, so each path of the table is made absolute."""
    settled = dict(table)
    settled["manifest-path"] = str(_crate_manifest(project_root, table))
    settled["python-source"] = source
    settled["python-packages"] = packages
    if "config" in table:
        # an entry is a file, or a `key = value` of its own
        settled["config"] = [
            str(project_root / entry) if (project_root / entry).is_file() else entry
            for entry in table["config"]
        ]
    data = table.get("data", f"{table['module-name']}.data")
    if "data" in table or (project_root / data).is_dir():
        settled["data"] = str(project_root / data)
    sbom = table.get("sbom")
    if isinstance(sbom, dict) and "include" in sbom:
        settled["sbom"] = {
            **sbom,
            "include": [str(project_root / path) for path in sbom["include"]],
        }
    return {
        "build-system": {
            "requires": [MATURIN_REQUIREMENT],
            "build-backend": "maturin",
        },
        "tool": {"maturin": settled},
    }


def _carry_toolchain(project_root: Path, staging: Path) -> None:
    """Have rustup choose the toolchain in `staging` that it does in the project."""
    for directory in (project_root, *project_root.parents):
        for name in ("rust-toolchain", "rust-toolchain.toml"):
            if (directory / name).is_file():
                shutil.copyfile(directory / name, staging / name)
                return


def _crate_manifest(project_root: Path, table: Mapping[str, Any]) -> Path:
    """The `Cargo.toml` of the extension: the one `manifest-path` names, or the one
    `maturin` looks for where there is none, which is in `rust/` first for a project
    whose packages are in a directory of their own."""
    if "manifest-path" in table:
        candidates = [project_root / table["manifest-path"]]
    else:
        candidates = [
            project_root / "Cargo.toml",
            project_root / "rust" / "Cargo.toml",
        ]
        if "python-source" in table or any(project_root.glob("src/*/__init__.*")):
            candidates.reverse()
    for candidate in candidates:
        if candidate.is_file():
            return _normal(candidate)
    raise BuildError(
        f"there is no `{candidates[0]}` to compile the extension from — "
        "`[tool.maturin] manifest-path` names the crate's `Cargo.toml`"
    )


def _normal(path: Path) -> Path:
    """`path` without its `..`, and with its symbolic links as they are written."""
    return Path(os.path.normpath(path))


def _extension_directories(table: Mapping[str, Any]) -> list[str]:
    """The directories a build of the extension module is kept in, relative to where
    packages are, `/`-separated: the package a dotted `module-name` names, and for a
    bare one, the package of its name, or beside the packages. A module `cffi` or
    `uniffi` binds is kept in a package of its own name there."""
    module = str(table["module-name"])
    package, _, name = module.rpartition(".")
    if package:
        parent = package.replace(".", "/")
        return [parent, f"{parent}/{name}"]
    return [name, ".", f"{name}/{name}"]


def _is_extension_artifact(path: str, table: Mapping[str, Any]) -> bool:
    """Whether `path`, relative to where packages are, is a build of the extension
    module, or its debug information: what `maturin develop` leaves in a source tree,
    by the names `maturin` leaves out of a wheel."""
    name = str(table["module-name"]).rpartition(".")[2]
    parts = PurePosixPath(path)
    bundle = next((part for part in parts.parts if part.endswith(".dSYM")), None)
    if bundle is not None:
        parts = PurePosixPath(*parts.parts[: parts.parts.index(bundle) + 1])
        file = bundle[: -len(".dSYM")]
    else:
        file = parts.name
        if not file.endswith(
            (".so", ".pyd", ".dll", ".dylib", ".dll.lib", ".dll.a", ".pdb", ".dwp")
        ):
            return False
    if parts.parent.as_posix() not in _extension_directories(table):
        return False
    return any(
        stem == name or stem.startswith((f"{name}.", f"{name}_d."))
        for stem in (file, file[len("lib") :] if file.startswith("lib") else file)
    )


def _recorded_compiled(tree: Path) -> list[Path]:
    """The files of the build `tree` an editable install compiled an extension into."""
    record = tree / COMPILED_EXTENSION_RECORD
    if not record.is_file():
        return []
    lines = record.read_text(encoding="utf-8").splitlines()
    return [tree / line for line in lines if (tree / line).is_file()]


class _File:
    """A file as it is now, to put back."""

    def __init__(self, path: Path) -> None:
        self.path = path
        self.contents = path.read_bytes()
        self.mode = path.stat().st_mode

    def restore(self) -> None:
        self.path.write_bytes(self.contents)
        self.path.chmod(self.mode)


@contextmanager
def _restored_on_failure(
    tree: Path, compiled: Iterable[Path]
) -> Generator[None, None, None]:
    """Put `compiled`, files of the build `tree`, back as they are now, and the record
    of them, if what is done meanwhile fails: an install imports from the tree."""
    record = tree / COMPILED_EXTENSION_RECORD
    files = [_File(path) for path in {*compiled, record} if path.is_file()]
    try:
        yield
    except BaseException:
        for file in files:
            file.restore()
        raise


def _discard_compiled(tree: Path) -> None:
    for path in _recorded_compiled(tree):
        path.unlink()
    if (tree / COMPILED_EXTENSION_RECORD).is_file():
        (tree / COMPILED_EXTENSION_RECORD).unlink()


def _is_beside(path: Path, compiled: Sequence[Path]) -> bool:
    """Whether `path` is a build of the module `compiled` is, for another python than
    it, which goes on importing `path` with `compiled` beside it."""

    def described(file: Path) -> tuple[Path, str, str]:
        # `_native.cpython-314-darwin.so` is for one python, where `_native.abi3.so`,
        # `_native.so` and `_native.pyd` are for each that can load them
        module, *tags, _ = file.name.split(".")
        return file.parent, module, "abi3" if not tags else tags[0]

    def is_free_threaded(tag: str) -> bool:
        return re.match(r"(cpython-|cp)\d+t\b", tag) is not None

    modules = {".so", ".pyd"}
    built = [described(file) for file in compiled if file.suffix in modules]
    if path.suffix not in modules or not built:
        return False
    directory, module, tag = described(path)
    return all(
        (directory, module) == (other_directory, other_module)
        and tag != other
        # no free-threaded python loads an `abi3` module, and any other prefers its own
        # to one, so it would import what the crate no longer compiles
        and (
            "abi3" not in (tag, other)
            or is_free_threaded(tag)
            or is_free_threaded(other)
        )
        for other_directory, other_module, other in built
    )


def _prebuilt_extensions(table: Mapping[str, Any], built: Staged) -> dict[str, str]:
    """Each build of the extension module the project keeps in its sources, by its
    path in the staged tree, with its path in the project.

    It was compiled on one machine for one python, so nothing built from the project
    holds it."""
    return {
        destination: source
        for destination, source in built.laid_out.items()
        if _is_extension_artifact(destination, table)
    }


def _say_left_out(prebuilt: Iterable[str]) -> None:
    for source in sorted(prebuilt):
        print(
            f"leaving out `{source}`: the extension is compiled from its crate",
            file=sys.stderr,
        )


def _check_crate_is_carried(
    project_root: Path, table: Mapping[str, Any], sources: Sequence[str]
) -> None:
    """Refuse a source distribution of `sources` without the crate of the extension, a
    crate that one takes by path, or a file configuring the build.

    Cargo needs each of them whatever else is so. It can need more, such as a workspace
    the crate is in, which building a wheel from the source distribution tells."""
    carried = {source.replace("\\", "/") for source in sources}

    def require(path: Path) -> None:
        if project_root not in path.parents:
            raise BuildError(
                f"the extension is compiled from `{path}`, which is outside the "
                "project, so a source distribution can't hold it"
            )
        name = path.relative_to(project_root).as_posix()
        if name not in carried:
            raise BuildError(
                f"the extension is compiled from `{name}`, which the source distribution "
                "would not hold: it is missing, or is left out by an `exclude` setting or "
                "for being in a directory that is never a source, as one named `target` or "
                "`env`, or a hidden one, is"
            )

    for entry in table.get("config", []):
        if (project_root / entry).is_file():
            require(_normal(project_root / entry))
    pending = [_crate_manifest(project_root, table)]
    seen: set[Path] = set()
    while pending:
        manifest = pending.pop()
        if manifest in seen:
            continue
        seen.add(manifest)
        require(manifest)
        crate = _parse_toml(manifest.read_bytes())
        pending += [
            _normal(manifest.parent / dependency["path"] / "Cargo.toml")
            for platform in (crate, *crate.get("target", {}).values())
            for kind in ("dependencies", "build-dependencies")
            for dependency in platform.get(kind, {}).values()
            if isinstance(dependency, dict) and "path" in dependency
        ]


# ── the project's own metadata ───────────────────────────────────────────────


def _merged_dependencies(
    metadata: Mapping[str, Any], introduced: Sequence[str]
) -> list[str]:
    """The project's dependencies, plus what lowering needs at run time.

    Building for an older python can put a name in the output that only
    `typing_extensions` has there, and the project never asked for it, so it
    cannot have declared it. A wheel that shipped without it would install
    cleanly and fail on the first import of the module that needs it.

    A project that already names the distribution keeps its own constraint: it
    knows something about the version it wants that this does not.
    """
    declared = list(metadata.get("dependencies", []))
    already = {_requirement_name(requirement) for requirement in declared}
    return declared + [
        requirement
        for requirement in introduced
        if _requirement_name(requirement) not in already
    ]


def _requirement_name(requirement: str) -> str:
    """The distribution a requirement names, normalized."""
    name = re.split(r"[\s<>=!~;\[(@]", requirement.strip(), maxsplit=1)[0]
    return _normalized_name(name)


def _read_document(project_root: Path) -> dict[str, Any]:
    """The project's `pyproject.toml`."""
    pyproject = project_root / "pyproject.toml"
    if not pyproject.is_file():
        raise BuildError("a basedpython project needs a `pyproject.toml`")
    return _parse_toml(pyproject.read_bytes())


def _read_project_metadata(project_root: Path) -> dict[str, Any]:
    """The `[project]` table, with anything dynamic settled.

    It is carried into the staged tree verbatim, because it is what becomes the
    wheel's core metadata. The one thing that cannot be carried is a dynamic
    version: the backend downstream has no way to compute one, and the place the
    version actually lives — a `.by` module — is not something it can read. So it
    is resolved here, from the python that module was transpiled into.
    """
    document = _read_document(project_root)
    metadata = dict(document.get("project", {}))
    if not metadata:
        raise BuildError("`pyproject.toml` has no `[project]` table to build from")

    dynamic = list(metadata.get("dynamic", []))
    if "version" in dynamic:
        metadata["version"] = _dynamic_version(project_root, document)
        dynamic.remove("version")
    if dynamic:
        raise BuildError(
            "this backend cannot resolve dynamic metadata "
            f"{', '.join(sorted(dynamic))} — declare it in `[project]` instead"
        )
    metadata.pop("dynamic", None)
    if "version" not in metadata:
        raise BuildError("`[project]` has neither a `version` nor a dynamic one")
    return metadata


def _dynamic_version(project_root: Path, document: Mapping[str, Any]) -> str:
    """Read `__version__` out of the module the project points at."""
    configured = (
        document.get("tool", {})
        .get("basedpython", {})
        .get("build", {})
        .get("version-from")
    )
    if not configured:
        raise BuildError(
            '`[project] dynamic = ["version"]` needs somewhere to read the version '
            'from — set `[tool.basedpython.build] version-from = "src/pkg/__init__.by"`'
        )
    source = project_root / configured
    if not source.is_file():
        raise BuildError(
            f"`build.version-from` points at `{configured}`, which is not a file"
        )

    for line in source.read_text(encoding="utf-8").splitlines():
        stripped = line.strip()
        # `__version__ = "1.2.3"`, however it is spelled around the assignment.
        # reading the text rather than importing keeps this from executing a
        # module that has not been transpiled yet
        if stripped.startswith("__version__"):
            _, _, value = stripped.partition("=")
            value = value.strip().split("#")[0].strip()
            if len(value) >= 2 and value[0] in "\"'" and value[-1] == value[0]:
                return value[1:-1]
    raise BuildError(f"`{configured}` has no `__version__` to read the version from")


def _parse_toml(contents: bytes) -> dict[str, Any]:
    try:
        import tomllib
    except ImportError:  # python < 3.11
        import tomli as tomllib  # type: ignore[no-redef]
    return tomllib.loads(contents.decode("utf-8"))


def _normalized_name(name: str) -> str:
    return re.sub(r"[-_.]+", "_", name).lower()


# ── writing the staged pyproject ─────────────────────────────────────────────


def _toml(document: Mapping[str, Any]) -> str:
    """Render a mapping as TOML.

    Only what a `[project]` table holds has to survive this: strings, numbers,
    booleans, arrays, tables, and arrays of tables. That is the whole of PEP 621,
    and rendering it here is what lets the project's metadata reach the packaging
    backend unaltered.
    """
    lines: list[str] = []
    _render_table(document, [], lines)
    return "\n".join(lines) + "\n"


def _render_table(
    table: Mapping[str, Any], path: Sequence[str], lines: list[str]
) -> None:
    scalars = {key: value for key, value in table.items() if not _is_table_like(value)}
    tables = {key: value for key, value in table.items() if _is_table_like(value)}

    if path and (scalars or not tables):
        lines.append(f"[{_render_key_path(path)}]")
    for key, value in scalars.items():
        lines.append(f"{_render_key(key)} = {_render_value(value)}")
    if path and (scalars or not tables):
        lines.append("")

    for key, value in tables.items():
        nested = [*path, key]
        if isinstance(value, dict):
            _render_table(value, nested, lines)
        else:
            for element in value:
                lines.append(f"[[{_render_key_path(nested)}]]")
                for inner_key, inner_value in element.items():
                    lines.append(
                        f"{_render_key(inner_key)} = {_render_value(inner_value)}"
                    )
                lines.append("")


def _is_table_like(value: Any) -> bool:
    if isinstance(value, dict):
        return True
    # an array of tables is rendered as `[[name]]` blocks; an array of anything
    # else is an ordinary inline array
    return (
        isinstance(value, list)
        and len(value) > 0
        and all(isinstance(element, dict) for element in value)
    )


def _render_key_path(path: Sequence[str]) -> str:
    return ".".join(_render_key(part) for part in path)


def _render_key(key: str) -> str:
    if key and all(character.isalnum() or character in "-_" for character in key):
        return key
    return _render_string(key)


def _render_value(value: Any) -> str:
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, str):
        return _render_string(value)
    if isinstance(value, (int, float)):
        return repr(value)
    if isinstance(value, dict):
        rendered = ", ".join(
            f"{_render_key(key)} = {_render_value(inner)}"
            for key, inner in value.items()
        )
        return "{" + rendered + "}"
    if isinstance(value, (list, tuple)):
        rendered = ", ".join(_render_value(element) for element in value)
        return "[" + rendered + "]"
    raise BuildError(
        f"`pyproject.toml` holds a value this backend cannot carry over: {value!r}"
    )


def _render_string(value: str) -> str:
    escaped = (
        value.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\n", "\\n")
        .replace("\r", "\\r")
        .replace("\t", "\\t")
    )
    return f'"{escaped}"'


# ── the `by` executable ──────────────────────────────────────────────────────


def _run_by(*arguments: str) -> str:
    executable = _by_executable()
    completed = subprocess.run(
        [executable, *arguments],
        stdout=subprocess.PIPE,
        check=False,
    )
    if completed.returncode != 0:
        raise BuildError(
            f"`by {' '.join(arguments)}` failed with exit code {completed.returncode}"
        )
    return completed.stdout.decode("utf-8")


def _packaging_arguments() -> list[str]:
    """The arguments that have `by build` check the project as it is packaged: on this python
    where the project says no other, against the directories packages are installed in here,
    which hold what the build required, then against the project's own environment, and
    failing on the files a wheel ships.

    The directories are named, as `by` can't tell them from where it is installed: `pip` puts
    what `[build-system] requires` names in one, and what the hooks above ask for in another."""
    project_root = Path.cwd().resolve()
    directories: dict[str, None] = {}
    for distribution in importlib.metadata.distributions():
        directory = Path(str(distribution.locate_file(""))).resolve()
        if directory != project_root:
            directories[str(directory)] = None
    major, minor = sys.version_info[:2]
    return [
        f"--packaging={major}.{minor}",
        *(f"--packages-from={path}" for path in directories),
    ]


def _by_executable() -> str:
    """Find the `by` that belongs to this installation.

    It ships in the same distribution as this module, so it is in this
    environment's scripts directory. Looking there first rather than on `PATH`
    means the build uses the transpiler it was installed with, not whichever one
    happens to be earlier in the shell's path.
    """
    name = "by.exe" if os.name == "nt" else "by"
    candidates = [
        Path(sysconfig.get_path("scripts")) / name,
        Path(sys.executable).parent / name,
    ]
    for candidate in candidates:
        if candidate.is_file():
            return str(candidate)
    found = shutil.which(name)
    if found:
        return found
    raise BuildError(
        "could not find the `by` executable, which is what builds a basedpython "
        "project. it is installed by the `basedpython` distribution — check that "
        "`[build-system] requires` names it"
    )
