"""Tests for the basedpython PEP 517 build backend.

Run with::

    uv run --no-project --with pytest pytest scripts/test_build_backend.py

What is covered here is everything the backend decides on its own: what the
staged `pyproject.toml` says, how a project's metadata survives being written
back out, and where a dynamic version comes from. The packaging itself is
`uv_build`'s, and the transpile is `by`'s; neither is reimplemented here, so
neither is tested here.
"""

# /// script
# requires-python = ">=3.11"
# dependencies = ["pytest"]
#
# # the backend under test is the one this checkout ships, not an installed copy
# [tool.ty.environment]
# extra-paths = ["../python"]
#
# # an inline `[tool.ty]` replaces the project's configuration, its overrides included,
# # so the settings `pyproject.toml` gives every other script are repeated here
# [tool.ty.project-manager]
# script = "uv"
#
# [tool.ty.analysis]
# return-type-inference = "always"
#
# [tool.ty.rules]
# truthiness-test-of-none-union = "warn"
# blanket-ignore-comment = "warn"
# missing-type-argument = "warn"
# possibly-unresolved-reference = "warn"
# unsound-return = "warn"
# unsound-yield = "warn"
# unsupported-dynamic-base = "warn"
# division-by-zero = "warn"
# dynamic-function-decorator-return = "warn"
# unsound-assignment = "warn"
# redundant-condition-strict = "warn"
# disjoint-cast = "warn"
# missing-direct-dependency = "warn"
# mismatched-enum-name = "warn"
# mismatched-namedtuple-name = "warn"
# ///

from __future__ import annotations

import contextlib
import os
import re
import sys
import tomllib
from collections.abc import Generator
from pathlib import Path
from typing import Any

# the backend is not part of this project — it ships in the `basedpython` wheel —
# so it is reached the way a test reaches it, and `[tool.ty.environment] root`
# tells the checker the same thing
sys.path.insert(0, str(Path(__file__).parent.parent / "python"))

from basedpython.build import (
    BuildError,
    Staged,
    _merged_dependencies,
    _python_tag,
    _read_project_metadata,
    _replace_tag,
    _rerecord,
    _retag,
    _retagged_name,
    _target_version,
    _toml,
    _write_staged_pyproject,
)


@contextlib.contextmanager
def reports(pattern: str) -> Generator[None, None, None]:
    """Assert that the block fails, with a message matching `pattern`.

    `pytest.raises` would say this, but pytest is not a dependency of this
    project — it is what runs the file, not what the file is written against —
    and an import of it is one the checker over `scripts/` cannot resolve.
    """
    try:
        yield
    except BuildError as error:
        assert re.search(pattern, str(error)), f"{pattern!r} does not match {error}"
    else:
        raise AssertionError(f"expected a failure matching {pattern!r}")


def render_and_parse(document: dict[str, Any]) -> dict[str, Any]:
    """A document, through the writer and back."""
    return tomllib.loads(_toml(document))


# ── the TOML the staged tree is described by ─────────────────────────────────


def test_scalars_survive_the_round_trip():
    document = {
        "project": {
            "name": "thing",
            "version": "1.2.3",
            "requires-python": ">=3.12",
            "keywords": ["a", "b"],
        }
    }
    assert render_and_parse(document) == document


def test_a_nested_table_survives_the_round_trip():
    document = {
        "project": {
            "name": "thing",
            "version": "1.0.0",
            "urls": {"Repository": "https://example.com/thing"},
            "optional-dependencies": {"dev": ["pytest>=8"]},
        }
    }
    assert render_and_parse(document) == document


def test_an_array_of_tables_survives_the_round_trip():
    document = {
        "project": {
            "name": "thing",
            "version": "1.0.0",
            "authors": [
                {"name": "A Person", "email": "a@example.com"},
                {"name": "Another"},
            ],
        }
    }
    assert render_and_parse(document) == document


def test_a_key_that_is_not_bare_is_quoted():
    """`[project.entry-points."my.group"]` is an ordinary shape, and a key with a
    dot in it splits into two tables unless it is quoted."""
    document = {
        "project": {
            "name": "thing",
            "version": "1.0.0",
            "entry-points": {"my.group": {"plugin": "thing:main"}},
        }
    }
    assert render_and_parse(document) == document


def test_a_string_that_needs_escaping_survives_the_round_trip():
    document = {
        "project": {
            "name": "thing",
            "version": "1.0.0",
            "description": 'a "quoted" \\ backslash\nand a newline',
        }
    }
    assert render_and_parse(document) == document


def test_booleans_and_numbers_are_rendered_as_themselves():
    document = {"tool": {"example": {"flag": True, "count": 3}}}
    assert render_and_parse(document) == document


def test_an_empty_array_stays_an_array():
    """`dependencies = []` is not an array of tables, however it looks."""
    document = {"project": {"name": "thing", "version": "1.0.0", "dependencies": []}}
    assert render_and_parse(document) == document


def test_a_value_that_cannot_be_carried_over_is_reported():
    with reports("cannot carry over"):
        _ = _toml({"project": {"name": "thing", "version": object()}})


# ── reading the project's own metadata ───────────────────────────────────────


def write_project(directory: Path, pyproject: str) -> Path:
    directory.mkdir(parents=True, exist_ok=True)
    (directory / "pyproject.toml").write_text(pyproject, encoding="utf-8")
    return directory


def test_the_project_table_is_carried_over_whole(tmp_path: Path):
    root = write_project(
        tmp_path,
        """
        [build-system]
        requires = ["basedpython"]
        build-backend = "basedpython.build"

        [project]
        name = "thing"
        version = "1.0.0"
        dependencies = ["packaging>=24"]
        """,
    )
    metadata = _read_project_metadata(root)
    assert metadata == {
        "name": "thing",
        "version": "1.0.0",
        "dependencies": ["packaging>=24"],
    }


def test_a_project_without_a_pyproject_is_reported(tmp_path: Path):
    with reports(r"needs a \`pyproject\.toml\`"):
        _ = _read_project_metadata(tmp_path)


def test_a_pyproject_without_a_project_table_is_reported(tmp_path: Path):
    root = write_project(tmp_path, '[build-system]\nrequires = ["basedpython"]\n')
    with reports("no `\\[project\\]` table"):
        _ = _read_project_metadata(root)


def test_a_dynamic_version_is_read_from_the_module_it_points_at(tmp_path: Path):
    root = write_project(
        tmp_path,
        """
        [project]
        name = "thing"
        dynamic = ["version"]

        [tool.basedpython.build]
        version-from = "src/thing/__init__.by"
        """,
    )
    module = root / "src" / "thing"
    module.mkdir(parents=True)
    (module / "__init__.by").write_text(
        '"""a docstring"""\n\n__version__ = "4.5.6"  # the one that counts\n',
        encoding="utf-8",
    )

    metadata = _read_project_metadata(root)
    assert metadata["version"] == "4.5.6"
    assert "dynamic" not in metadata


def test_a_dynamic_version_with_nowhere_to_read_it_from_is_reported(
    tmp_path: Path,
):
    root = write_project(
        tmp_path,
        '[project]\nname = "thing"\ndynamic = ["version"]\n',
    )
    with reports("version-from"):
        _ = _read_project_metadata(root)


def test_a_version_source_without_a_version_is_reported(tmp_path: Path):
    root = write_project(
        tmp_path,
        """
        [project]
        name = "thing"
        dynamic = ["version"]

        [tool.basedpython.build]
        version-from = "empty.by"
        """,
    )
    (root / "empty.by").write_text("x = 1\n", encoding="utf-8")
    with reports("no `__version__`"):
        _ = _read_project_metadata(root)


def test_other_dynamic_metadata_is_reported_rather_than_dropped(tmp_path: Path):
    """Silently dropping it would ship a wheel missing what the project declared."""
    root = write_project(
        tmp_path,
        '[project]\nname = "thing"\nversion = "1.0.0"\ndynamic = ["readme"]\n',
    )
    with reports("readme"):
        _ = _read_project_metadata(root)


# ── describing the staged tree to the backend that packages it ───────────────


def staged_pyproject(tmp_path: Path, pyproject: str, built: Staged) -> dict[str, Any]:
    """The document written into the staging directory for a project."""
    root = write_project(tmp_path / "project", pyproject)
    staging = tmp_path / "staging"
    staging.mkdir()

    previous = Path.cwd()
    os.chdir(root)
    try:
        _write_staged_pyproject(staging, built)
    finally:
        os.chdir(previous)
    return tomllib.loads((staging / "pyproject.toml").read_text(encoding="utf-8"))


PROJECT = """
[build-system]
requires = ["basedpython"]
build-backend = "basedpython.build"

[project]
name = "thing"
version = "1.0.0"
"""


def test_the_staged_project_is_packaged_by_the_delegate(tmp_path: Path):
    """The project's own `pyproject.toml` names this backend. Handed back
    unchanged it would build the project again, forever."""
    document = staged_pyproject(
        tmp_path, PROJECT, Staged(sources=[], packages=["thing"])
    )
    assert document["build-system"]["build-backend"] == "uv_build"
    assert document["project"]["name"] == "thing"


def test_the_staged_tree_is_its_own_module_root(tmp_path: Path):
    """`by build` already resolved the layout, so `src/pkg` arrives as `pkg`."""
    document = staged_pyproject(
        tmp_path, PROJECT, Staged(sources=[], packages=["alpha", "beta"])
    )
    assert document["tool"]["uv"]["build-backend"]["module-root"] == ""
    assert document["tool"]["uv"]["build-backend"]["module-name"] == ["alpha", "beta"]


def test_a_project_with_no_package_to_ship_is_reported(tmp_path: Path):
    with reports("no package to build a wheel from"):
        _ = staged_pyproject(tmp_path, PROJECT, Staged(sources=[], packages=[]))


def staged_beside(
    tmp_path: Path,
    project: str,
    files: list[str],
    sources: list[str],
    laid_out: dict[str, str] | None = None,
) -> tuple[set[str], dict[str, Any]]:
    """The files staged beside the staged `pyproject.toml` of a project holding
    `files`, of which the build read `sources` and laid out `laid_out`, each
    path of the staged tree from its project file, and that `pyproject.toml`."""
    root = write_project(tmp_path / "project", PROJECT + project)
    for name in files:
        (root / name).parent.mkdir(parents=True, exist_ok=True)
        (root / name).write_text(name, encoding="utf-8")
    staging = tmp_path / "staging"
    for destination, source in (laid_out or {}).items():
        (staging / destination).parent.mkdir(parents=True, exist_ok=True)
        (staging / destination).write_text(source, encoding="utf-8")
    staging.mkdir(exist_ok=True)
    laid_out_before = set((laid_out or {}).keys())

    previous = Path.cwd()
    os.chdir(root)
    try:
        _write_staged_pyproject(
            staging,
            Staged(sources=sources, packages=["thing"], laid_out=laid_out),
        )
    finally:
        os.chdir(previous)
    carried = {
        path.relative_to(staging).as_posix()
        for path in staging.rglob("*")
        if path.is_file()
        and path.name != "pyproject.toml"
        and path.relative_to(staging).as_posix() not in laid_out_before
    }
    document = tomllib.loads((staging / "pyproject.toml").read_text(encoding="utf-8"))
    return carried, document


def carried(
    tmp_path: Path,
    project: str,
    files: list[str],
    sources: list[str],
    laid_out: dict[str, str] | None = None,
) -> set[str]:
    """The files carried in beside the staged `pyproject.toml` (`staged_beside`)."""
    return staged_beside(tmp_path, project, files, sources, laid_out)[0]


def license_files(tmp_path: Path, patterns: str, files: list[str]) -> list[str]:
    """What the staged `pyproject.toml` says `license-files` is, of a project
    holding `files`, all of which the build read, that says it is `patterns`."""
    _, document = staged_beside(tmp_path, f"license-files = {patterns}\n", files, files)
    return document["project"]["license-files"]


def test_the_readme_and_license_files_are_carried_beside_the_packages(tmp_path: Path):
    """The delegate reads them from the staged tree, at the paths the metadata
    gives, and the build lays out only the packages and modules a wheel
    installs."""
    files = ["README.md", "LICENSE", "licenses/a.txt", "licenses/b.txt", "notes.txt"]
    assert carried(
        tmp_path,
        'readme = "README.md"\nlicense-files = ["LICENSE", "licenses/*.txt"]\n',
        files,
        files,
    ) == {"README.md", "LICENSE", "licenses/a.txt", "licenses/b.txt"}


def test_a_readme_and_license_table_name_their_files(tmp_path: Path):
    files = ["docs/README.rst", "COPYING"]
    assert carried(
        tmp_path,
        'readme = { file = "docs/README.rst", content-type = "text/x-rst" }\n'
        'license = { file = "COPYING" }\n',
        files,
        files,
    ) == {"docs/README.rst", "COPYING"}


def test_a_file_the_build_did_not_read_is_not_carried(tmp_path: Path):
    """The source distribution holds only what the build read, so a wheel
    packaged from it could not name anything else."""
    assert carried(
        tmp_path,
        'readme = "README.md"\nlicense-files = ["LICENSE*"]\n',
        ["README.md", "LICENSE", "LICENSE.excluded"],
        ["LICENSE"],
    ) == {"LICENSE"}


def test_a_named_file_is_the_file_the_build_read_whatever_it_is_spelled(
    tmp_path: Path,
):
    """A path names the file it is on disk, which the delegate reads through
    the file system, and is carried under the spelling the metadata gives."""
    root = tmp_path / "project"
    (root / "docs").mkdir(parents=True)
    (root / "README.md").write_text("readme", encoding="utf-8")
    os.link(root / "README.md", root / "docs" / "linked.md")
    assert carried(tmp_path, 'readme = "docs/linked.md"\n', [], ["README.md"]) == {
        "docs/linked.md"
    }


def test_a_named_file_spelled_in_another_case_is_carried_on_a_file_system_that_folds_case(
    tmp_path: Path,
):
    (tmp_path / "probe").write_text("", encoding="utf-8")
    if not (tmp_path / "PROBE").exists():
        return
    assert carried(
        tmp_path,
        'readme = "readme.md"\nlicense = { file = "license" }\n',
        ["README.md", "LICENSE"],
        ["README.md", "LICENSE"],
    ) == {"readme.md", "license"}


def test_a_named_file_landing_on_one_the_build_laid_out_is_reported(tmp_path: Path):
    """`src/docs/index.md` of a package `docs` is laid out at `docs/index.md`,
    where a readme `docs/index.md` would be carried over it, so the wheel's
    package would ship the readme."""
    with reports("`docs/index.md`.*`src/docs/index.md`"):
        _ = carried(
            tmp_path,
            'readme = "docs/index.md"\n',
            ["docs/index.md", "src/docs/index.md"],
            ["docs/index.md", "src/docs/index.md"],
            {"docs/index.md": "src/docs/index.md"},
        )


def test_a_named_file_the_build_laid_out_where_it_is_carried_is_left_alone(
    tmp_path: Path,
):
    assert (
        carried(
            tmp_path,
            'license-files = ["thing/LICENSE"]\n',
            ["thing/LICENSE"],
            ["thing/LICENSE"],
            {"thing/LICENSE": "thing/LICENSE"},
        )
        == set()
    )


def test_a_license_glob_matching_the_project_file_is_reported(tmp_path: Path):
    """The project's own `pyproject.toml` is a file the build read, and the
    staged tree has its own."""
    with reports("`pyproject.toml`.*writes the staged `pyproject.toml`"):
        _ = staged_beside(
            tmp_path,
            'license-files = ["*"]\n',
            ["LICENSE"],
            ["LICENSE", "pyproject.toml"],
        )


def test_license_files_are_resolved_against_what_the_build_read(tmp_path: Path):
    """The delegate globs the staged tree, which holds a package's copy of a
    license file beside the one carried in, so the staged metadata names the
    files the patterns matched in the project rather than the patterns."""
    files = ["LICENSE", "src/thing/_vendor/LICENSE.txt"]
    root = tmp_path / "project"
    (root / ".venv" / "lib").mkdir(parents=True)
    (root / ".venv" / "lib" / "LICENSE").write_text("", encoding="utf-8")
    assert license_files(tmp_path, '["LICENSE", "**/LICENSE*"]', files) == files


def test_a_license_glob_is_matched_as_pep_639_says(tmp_path: Path):
    files = [
        "LICENSE",
        "LICENSE.txt",
        "licenses/a/MIT.txt",
        "licenses/b.txt",
        "NOTICE",
    ]
    for patterns, matched in [
        ('["LICENSE*"]', ["LICENSE", "LICENSE.txt"]),
        ('["LICENSE**"]', ["LICENSE", "LICENSE.txt"]),
        ('["licenses/*"]', ["licenses/b.txt"]),
        ('["licenses/**"]', ["licenses/a/MIT.txt", "licenses/b.txt"]),
        ('["**/MIT.txt"]', ["licenses/a/MIT.txt"]),
        ('["LICENSE.tx?"]', ["LICENSE.txt"]),
        ('["[LN]*[ET]"]', ["LICENSE", "NOTICE"]),
    ]:
        directory = tmp_path / patterns.strip('[]"').replace("*", "s").replace("?", "q")
        assert license_files(directory, patterns, files) == matched, patterns


def test_a_license_glob_that_is_not_valid_is_reported(tmp_path: Path):
    for patterns, why in [
        ('["../LICENSE"]', "climb out"),
        ('["/LICENSE"]', "relative"),
        ('["LICENSE***"]', "more than two"),
        ('["**LICENSE"]', "followed by"),
        ('["LICENSE+"]', "no character"),
        ('["LICENSE[!a]"]', "letters"),
        ('["LICENSE\\\\x"]', "no character"),
    ]:
        with reports(why):
            _ = license_files(tmp_path / str(len(why)), patterns, ["LICENSE"])


def test_a_license_glob_matching_nothing_is_reported(tmp_path: Path):
    for patterns in ['[""]', '["COPYING"]']:
        with reports("matches no file"):
            _ = license_files(tmp_path / str(len(patterns)), patterns, ["LICENSE"])


def test_license_files_that_are_not_a_list_are_reported(tmp_path: Path):
    with reports("has to be a list"):
        _ = license_files(tmp_path, '"LICENSE"', ["LICENSE"])


# ── what lowering needs at run time ──────────────────────────────────────────


def test_a_dependency_lowering_introduced_is_declared():
    """Building for an older python can put a name in the output that only
    `typing_extensions` has there. The project never asked for it, so it cannot
    have declared it — and a wheel without it fails on the first import."""
    merged = _merged_dependencies(
        {"dependencies": ["packaging>=24"]}, ["typing_extensions>=4.12"]
    )
    assert merged == ["packaging>=24", "typing_extensions>=4.12"]


def test_a_project_with_no_dependencies_still_gets_what_it_needs():
    assert _merged_dependencies({}, ["typing_extensions>=4.12"]) == [
        "typing_extensions>=4.12"
    ]


def test_nothing_is_added_when_lowering_needed_nothing():
    assert _merged_dependencies({"dependencies": ["packaging>=24"]}, []) == [
        "packaging>=24"
    ]


def test_a_constraint_the_project_already_declared_is_left_alone():
    """It knows something about the version it wants that this does not."""
    merged = _merged_dependencies(
        {"dependencies": ["typing_extensions==4.13.2"]}, ["typing_extensions>=4.12"]
    )
    assert merged == ["typing_extensions==4.13.2"]


def test_a_declaration_is_matched_however_it_is_spelled():
    """`typing-extensions` and `typing_extensions` are one distribution, and a
    requirement can carry an extra, a marker or a comparator after the name."""
    for spelling in (
        "typing-extensions",
        "Typing_Extensions >= 4.0",
        "typing-extensions[all]>=4",
        'typing_extensions>=4; python_version < "3.11"',
    ):
        merged = _merged_dependencies(
            {"dependencies": [spelling]}, ["typing_extensions>=4.12"]
        )
        assert merged == [spelling], spelling


# ── tagging a wheel for the python it was lowered for ────────────────────────


def test_the_target_version_comes_from_the_config_setting():
    assert _target_version({"python-version": "3.12"}) == "3.12"
    assert _target_version(None) is None
    assert _target_version({}) is None
    assert _target_version({"other": "x"}) is None


def test_a_target_that_is_not_a_python_version_is_reported():
    for bad in ("3", "py312", "3.12.1", "latest", ""):
        with reports("python version"):
            _ = _target_version({"python-version": bad})


def test_a_version_becomes_the_tag_an_installer_selects_on():
    assert _python_tag("3.9") == "py39"
    assert _python_tag("3.13") == "py313"


def test_only_the_python_field_of_the_name_changes():
    assert (
        _retagged_name("thing-1.0-py3-none-any.whl", "py313")
        == "thing-1.0-py313-none-any.whl"
    )
    # a version with its own hyphens leaves the three tag fields where they are
    assert (
        _retagged_name("thing-1.0-rc1-py3-none-any.whl", "py39")
        == "thing-1.0-rc1-py39-none-any.whl"
    )


def test_a_name_that_is_not_a_wheel_is_reported():
    with reports("re-tag"):
        _ = _retagged_name("nonsense.whl", "py39")


def test_the_tag_line_is_rewritten_and_the_rest_is_left_alone():
    original = b"Wheel-Version: 1.0\nGenerator: uv 0.12.5\nRoot-Is-Purelib: true\nTag: py3-none-any\n"
    rewritten = _replace_tag(original, "py311")
    assert b"Tag: py311-none-any\n" in rewritten
    assert b"Generator: uv 0.12.5\n" in rewritten
    assert b"Root-Is-Purelib: true\n" in rewritten


def test_a_wheel_with_no_tag_to_rewrite_is_reported():
    with reports("`Tag:`"):
        _ = _replace_tag(b"Wheel-Version: 1.0\n", "py39")


def test_the_record_restates_the_file_that_changed():
    """`RECORD` is what an installer verifies against, so a file rewritten
    without it is a wheel that reports itself as corrupt."""
    record = (
        b"thing/__init__.py,sha256=AAA,0\n"
        b"thing-1.0.dist-info/WHEEL,sha256=STALE,10\n"
        b"thing-1.0.dist-info/RECORD,,\n"
    )
    rewritten = _rerecord(record, "thing-1.0.dist-info/WHEEL", b"Tag: py39-none-any\n")
    lines = rewritten.decode().splitlines()
    assert lines[0] == "thing/__init__.py,sha256=AAA,0"
    assert lines[1].startswith("thing-1.0.dist-info/WHEEL,sha256=")
    assert not lines[1].endswith("STALE,10")
    assert lines[1].endswith(",19")
    assert lines[2] == "thing-1.0.dist-info/RECORD,,"


def test_a_record_that_does_not_mention_the_file_is_reported():
    with reports("RECORD"):
        _ = _rerecord(b"thing/__init__.py,sha256=AAA,0\n", "missing/WHEEL", b"")


def build_wheel_fixture(directory: Path) -> Path:
    """A minimal but valid wheel, tagged generically."""
    import zipfile

    wheel = directory / "thing-1.0-py3-none-any.whl"
    metadata = b"Wheel-Version: 1.0\nGenerator: test\nRoot-Is-Purelib: true\nTag: py3-none-any\n"
    with zipfile.ZipFile(wheel, "w") as archive:
        archive.writestr("thing/__init__.py", "x = 1\n")
        archive.writestr("thing-1.0.dist-info/WHEEL", metadata)
        archive.writestr("thing-1.0.dist-info/METADATA", "Name: thing\n")
        archive.writestr(
            "thing-1.0.dist-info/RECORD",
            "thing/__init__.py,sha256=AAA,6\n"
            f"thing-1.0.dist-info/WHEEL,sha256=STALE,{len(metadata)}\n"
            "thing-1.0.dist-info/RECORD,,\n",
        )
    return wheel


def test_a_retagged_wheel_keeps_everything_but_its_tag(tmp_path: Path):
    import base64
    import hashlib
    import zipfile

    wheel = build_wheel_fixture(tmp_path)
    name = _retag(wheel, "3.13")

    assert name == "thing-1.0-py313-none-any.whl"
    assert not wheel.exists(), "the wheel under the old name is gone"

    with zipfile.ZipFile(tmp_path / name) as archive:
        assert archive.read("thing/__init__.py") == b"x = 1\n"
        assert b"Tag: py313-none-any" in archive.read("thing-1.0.dist-info/WHEEL")

        # and the record agrees with what is actually in the archive, or an
        # installer reports the wheel as corrupt
        payload = archive.read("thing-1.0.dist-info/WHEEL")
        digest = base64.urlsafe_b64encode(hashlib.sha256(payload).digest()).rstrip(b"=")
        recorded = archive.read("thing-1.0.dist-info/RECORD").decode()
        assert f"sha256={digest.decode()},{len(payload)}" in recorded


def test_a_retagged_wheel_keeps_the_modes_it_arrived_with(tmp_path: Path):
    """A wheel's entries carry their mode, and an installer honours it — so a
    script in `.data/scripts/` that arrives executable has to leave executable.
    Rebuilding each entry's metadata instead of reusing it made every one
    `0o644`."""
    import zipfile

    wheel = tmp_path / "thing-1.0-py3-none-any.whl"
    metadata = b"Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n"
    script = b"#!/bin/sh\necho hi\n"
    with zipfile.ZipFile(wheel, "w") as archive:
        executable = zipfile.ZipInfo("thing-1.0.data/scripts/tool")
        executable.external_attr = (0o755 << 16) | 0o100000
        archive.writestr(executable, script)
        archive.writestr("thing-1.0.dist-info/WHEEL", metadata)
        archive.writestr(
            "thing-1.0.dist-info/RECORD",
            f"thing-1.0.data/scripts/tool,sha256=x,{len(script)}\n"
            f"thing-1.0.dist-info/WHEEL,sha256=y,{len(metadata)}\n"
            "thing-1.0.dist-info/RECORD,,\n",
        )

    name = _retag(wheel, "3.13")

    with zipfile.ZipFile(tmp_path / name) as archive:
        mode = archive.getinfo("thing-1.0.data/scripts/tool").external_attr >> 16
        assert mode == 0o755, f"expected 0o755, got {mode:o}"
        assert archive.read("thing-1.0.data/scripts/tool") == script
