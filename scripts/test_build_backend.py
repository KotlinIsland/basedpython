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
import json
import os
import re
import sys
import tomllib
import zipfile
from collections.abc import Generator
from pathlib import Path
from typing import Any

# the backend is not part of this project — it ships in the `basedpython` wheel —
# so it is reached the way a test reaches it, and `[tool.ty.environment] root`
# tells the checker the same thing
sys.path.insert(0, str(Path(__file__).parent.parent / "python"))

import basedpython.build
import pytest
from basedpython.build import (
    BuildError,
    Staged,
    _check_crate_is_carried,
    _checking_requirements,
    _crate_manifest,
    _discard_compiled,
    _is_beside,
    _is_extension_artifact,
    _maturin_table,
    _maturin_tables,
    _MaturinPackager,
    _merged_dependencies,
    _packaging_arguments,
    _packaging_requirements,
    _prebuilt_extensions,
    _python_tag,
    _read_project_metadata,
    _replace_tag,
    _rerecord,
    _retag,
    _retagged_name,
    _target_version,
    _toml,
    _uv_build_tables,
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
        _write_staged_pyproject(staging, built, _uv_build_tables(built))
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
        built = Staged(sources=sources, packages=["thing"], laid_out=laid_out)
        _write_staged_pyproject(staging, built, _uv_build_tables(built))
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


# ── a rust extension ─────────────────────────────────────────────────────────

CRATE = '[package]\nname = "native"\nversion = "0.1.0"\n'

EXTENSION: dict[str, Any] = {
    "manifest-path": "native/Cargo.toml",
    "module-name": "thing._native",
}


def test_a_project_with_a_rust_extension_needs_maturin(tmp_path: Path):
    plain = write_project(tmp_path / "plain", PROJECT)
    assert _packaging_requirements(plain)[0].startswith("uv_build")
    extension = write_project(
        tmp_path / "extension",
        f'{PROJECT}[tool.maturin]\nmodule-name = "thing._native"\n',
    )
    requirements = _packaging_requirements(extension)
    assert requirements[0].startswith("maturin")
    assert not any(needed.startswith("uv_build") for needed in requirements)


def test_the_build_needs_what_the_project_depends_on(tmp_path: Path):
    project = write_project(
        tmp_path,
        '[project]\nname = "My.Thing"\nversion = "1"\n'
        'dependencies = ["attrs>=23", "my-thing[extra]", "tomli; python_version < \'3.11\'"]\n'
        '[dependency-groups]\ndev = ["pytest"]\n',
    )
    needed = ["attrs>=23", "tomli; python_version < '3.11'"]
    assert _checking_requirements(project) == needed


def test_a_dependency_on_an_extra_of_the_project_is_what_the_extra_lists(
    tmp_path: Path,
):
    project = write_project(
        tmp_path,
        """[project]
name = "My.Thing"
version = "1"
dependencies = [
    "my_thing[Yaml, all]; os_name == 'posix'",
    "my-thing@https://example.invalid/thing.whl",
    "my-thing[missing]",
]

[project.optional-dependencies]
yaml = ["pyyaml>=6", "tomli; python_version < '3.11'"]
all = ["my-thing[all]", "direct @ https://example.invalid/a;b.whl"]
unused = ["rich"]
""",
    )
    assert _checking_requirements(project) == [
        "pyyaml>=6 ; os_name == 'posix'",
        "tomli ; (python_version < '3.11') and (os_name == 'posix')",
        "direct @ https://example.invalid/a;b.whl ; os_name == 'posix'",
    ]


@pytest.mark.parametrize(
    ("written", "reported"),
    [
        ("project = []\n", "`project`"),
        ("[project]\nname = 1\n", "`project.name`"),
        ('[project]\ndependencies = "attrs"\n', "`project.dependencies`"),
        ("[project]\ndependencies = [1]\n", "`project.dependencies`"),
        ('[project.dependencies]\nattrs = "*"\n', "`project.dependencies`"),
        (
            "[project]\noptional-dependencies = []\n",
            "`project.optional-dependencies`",
        ),
        (
            '[project.optional-dependencies]\na = "attrs"\n',
            "`project.optional-dependencies.a`",
        ),
    ],
)
def test_a_malformed_dependency_is_reported(
    written: str, reported: str, tmp_path: Path
):
    with pytest.raises(BuildError, match=re.escape(reported)):
        _ = _checking_requirements(write_project(tmp_path, written))


def test_a_build_names_each_directory_packages_are_installed_in(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    """`pip` puts what `[build-system] requires` names in one, and what the hooks ask for in
    another. the project's own directory can hold the metadata of an old install."""
    root = tmp_path.resolve()
    project, overlay, normal = root / "project", root / "overlay", root / "normal"
    for directory, name in [
        (project, "thing"),
        (overlay, "basedpython"),
        (overlay, "uv_build"),
        (normal, "attrs"),
    ]:
        metadata = directory / f"{name}-1.dist-info" / "METADATA"
        metadata.parent.mkdir(parents=True)
        _ = metadata.write_text(f"Metadata-Version: 2.1\nName: {name}\nVersion: 1\n")
    monkeypatch.chdir(project)
    monkeypatch.setattr(sys, "path", [str(project), str(overlay), str(normal)])
    major, minor = sys.version_info[:2]
    assert _packaging_arguments() == [
        f"--packaging={major}.{minor}",
        f"--packages-from={overlay}",
        f"--packages-from={normal}",
    ]


@pytest.mark.parametrize(
    "hook",
    [
        basedpython.build.get_requires_for_build_wheel,
        basedpython.build.get_requires_for_build_editable,
        basedpython.build.get_requires_for_build_sdist,
    ],
)
def test_each_hook_asks_for_what_the_project_depends_on(
    hook: Any, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    # a source distribution is laid out by the same checked build a wheel is
    monkeypatch.chdir(
        write_project(
            tmp_path,
            '[project]\nname = "thing"\nversion = "1"\ndependencies = ["attrs"]\n',
        )
    )
    assert hook()[-1] == "attrs"
    assert hook()[0].startswith("uv_build")


def test_the_paths_of_the_maturin_table_are_made_absolute(tmp_path: Path):
    """`maturin` reads the table from the staged tree, which holds none of them."""
    root = tmp_path.resolve()
    crate = root / "native" / "Cargo.toml"
    crate.parent.mkdir()
    _ = crate.write_text(CRATE)
    _ = (root / "release.toml").write_text("")
    table = {
        **EXTENSION,
        "strip": True,
        "data": "extra",
        "sbom": {"include": ["a"]},
        "config": ["release.toml", "build.jobs = 1"],
    }
    settled = _maturin_tables(root, table, ["other", "thing"], ".")["tool"]["maturin"]
    assert settled == {
        "manifest-path": str(crate),
        "module-name": "thing._native",
        "strip": True,
        "python-source": ".",
        "python-packages": ["other", "thing"],
        "data": str(root / "extra"),
        "config": [str(root / "release.toml"), "build.jobs = 1"],
        "sbom": {"include": [str(root / "a")]},
    }


def test_a_maturin_table_that_chooses_what_ships_is_reported():
    for key in ("include", "exclude", "python-packages"):
        with reports(re.escape(f"`[tool.maturin] {key}`")):
            _ = _maturin_table({"tool": {"maturin": {**EXTENSION, key: ["x"]}}})


def test_a_maturin_table_that_profiles_is_reported():
    for key in ("pgo-command", "pgo-dependency-group"):
        with reports("profile-guided"):
            _ = _maturin_table({"tool": {"maturin": {**EXTENSION, key: "bench"}}})


def test_a_rust_extension_asks_for_what_compiles_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    root = write_project(
        tmp_path,
        f'{PROJECT}[tool.maturin]\nmodule-name = "thing._native"\nbindings = "cffi"\n',
    )
    monkeypatch.delenv("MATURIN_NO_INSTALL_RUST", raising=False)
    monkeypatch.setattr("shutil.which", lambda _: None)
    assert _packaging_requirements(root)[1:] == ["puccinialin", "cffi"]
    monkeypatch.setenv("MATURIN_NO_INSTALL_RUST", "1")
    assert _packaging_requirements(root)[1:] == ["cffi"]


def test_the_crate_is_looked_for_where_maturin_does(tmp_path: Path):
    root = tmp_path.resolve()
    with reports("Cargo.toml` to compile the extension from"):
        _ = _crate_manifest(root, {})
    (root / "rust").mkdir()
    (root / "rust" / "Cargo.toml").touch()
    assert _crate_manifest(root, {}) == root / "rust" / "Cargo.toml"
    (root / "Cargo.toml").touch()
    assert _crate_manifest(root, {}) == root / "Cargo.toml"
    (root / "src" / "thing").mkdir(parents=True)
    (root / "src" / "thing" / "__init__.by").touch()
    assert _crate_manifest(root, {}) == root / "rust" / "Cargo.toml"


def test_the_module_of_another_python_is_kept_beside_the_one_compiled():
    tree = Path("tree")
    this = tree / "_native.cpython-314-darwin.so"
    assert _is_beside(tree / "_native.cpython-313-darwin.so", [this])
    assert _is_beside(tree / "_native.cp313-win_amd64.pyd", [this])
    for other in (
        # the same python would import one of the two
        "_native.cpython-314-darwin.so",
        "_native.abi3.so",
        "_native.so",
        # the module was renamed, or moved
        "_other.cpython-313-darwin.so",
        "sub/_native.cpython-313-darwin.so",
    ):
        assert not _is_beside(tree / other, [this]), other
    stable = tree / "_native.abi3.so"
    assert not _is_beside(this, [stable])
    # a free-threaded python loads no `abi3` module
    threaded = tree / "_native.cpython-314t-darwin.so"
    assert _is_beside(threaded, [stable])
    assert _is_beside(stable, [threaded])


@pytest.fixture
def tree(tmp_path: Path) -> Path:
    """A build tree an install compiled `thing._native` into."""
    tree = tmp_path / "build"
    package = tree / "src" / "thing"
    package.mkdir(parents=True)
    _ = (package / "__init__.py").write_text("")
    _ = (package / "_native.cpython-313-darwin.so").write_text("3.13")
    record = {"installs": {"thing": ["src"]}}
    _ = (tree / "_by_build.json").write_text(json.dumps(record))
    _ = (tree / ".by-extension").write_text("src/thing/_native.cpython-313-darwin.so\n")
    return tree


def compile_into(
    tree: Path, monkeypatch: pytest.MonkeyPatch, module: str, *files: str
) -> None:
    """Compile `module` into `tree` as an install does, writing `files` of `src`."""
    tag = "cp314-cp314-macosx_11_0_arm64"
    monkeypatch.setitem(sys.modules, "maturin", StandInMaturin(tag))
    root = write_project(tree.parent / module, PROJECT)
    (root / "Cargo.toml").touch()
    packager = _MaturinPackager(root, {"module-name": module}, None, None, True)
    # python before 3.14 imports from the tree too
    assert packager.lowered_for is None
    holding = packager._package_directory(tree)
    assert (holding is None) == ("." not in module)
    with packager._compiling_into(tree, holding):
        for file in files:
            path = tree / "src" / file
            path.parent.mkdir(exist_ok=True)
            _ = path.write_text("3.14")
        if not files:
            _ = (tree / "src" / "thing" / "_native.cpython-314-darwin.so").touch()
            raise KeyError


def compiled_files(tree: Path) -> list[str]:
    """What `tree` holds beside the package, which has to be what it records."""
    held = {
        path.relative_to(tree).as_posix()
        for path in (tree / "src").rglob("*")
        if path.is_file() and path != tree / "src" / "thing" / "__init__.py"
    }
    record = tree / ".by-extension"
    assert held == set(record.read_text().splitlines() if record.is_file() else [])
    return sorted(name[len("src/thing/") :] for name in held)


def test_a_tree_holds_the_module_each_install_compiled(
    tree: Path, monkeypatch: pytest.MonkeyPatch
):
    earlier = "_native.cpython-313-darwin.so"
    with contextlib.suppress(KeyError):
        compile_into(tree, monkeypatch, "thing._native")
    assert compiled_files(tree) == [earlier]
    compile_into(
        tree, monkeypatch, "thing._native", "thing/_native.cpython-314-darwin.so"
    )
    assert compiled_files(tree) == [earlier, "_native.cpython-314-darwin.so"]
    # renamed, to one `cffi` binds, and back
    files = ("thing/_core/__init__.py", "thing/_core/lib_core.so")
    compile_into(tree, monkeypatch, "thing._core", *files)
    assert compiled_files(tree) == ["_core/__init__.py", "_core/lib_core.so"]
    compile_into(tree, monkeypatch, "thing._native", "thing/_native.abi3.so")
    assert compiled_files(tree) == ["_native.abi3.so"]
    # a module of no package is in the editable wheel
    compile_into(tree, monkeypatch, "_native", "../_native.so")
    assert compiled_files(tree) == []


def test_a_tree_holds_no_module_of_an_extension_the_project_dropped(tree: Path):
    _discard_compiled(tree)
    assert compiled_files(tree) == []


class StandInMaturin:
    """A `maturin` that tags each wheel `tag`, but `built_tag` the ones it builds."""

    def __init__(self, tag: str, built_tag: str | None = None) -> None:
        self.tag = tag
        self.built_tag = built_tag or tag
        self.settings: list[Any] = []
        self.toolchains: list[bool] = []

    def prepare_metadata_for_build_wheel(self, out: str, settings: Any) -> str:
        self.settings.append(settings)
        self.toolchains.append(Path("rust-toolchain.toml").is_file())
        info = Path(out) / "thing-1.0.0.dist-info"
        info.mkdir()
        _ = (info / "WHEEL").write_text(f"Wheel-Version: 1.0\nTag: {self.tag}\n")
        return info.name

    def build_wheel(self, out: str, settings: Any) -> str:
        self.settings.append(settings)
        wheel = Path(out) / f"thing-1.0.0-{self.built_tag}.whl"
        with zipfile.ZipFile(wheel, "w") as archive:
            for path in sorted(Path("thing").rglob("*")):
                if path.name != "dropped.txt":
                    archive.write(path)
        return wheel.name


@pytest.fixture
def extension_project(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """A project with an extension, whose build lays out a package holding a build of
    it, and records the python it was asked to lower for."""
    root = write_project(
        tmp_path / "project",
        f'{PROJECT}[tool.maturin]\nmodule-name = "thing._native"\n',
    )
    _ = (root / "Cargo.toml").write_text(CRATE)
    _ = (root / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "stable"\n')

    def stage(staging: Path, python_version: str | None = None) -> Staged:
        package = staging / "thing"
        package.mkdir(parents=True)
        _ = (package / "__init__.py").write_text(f"LOWERED = {python_version!r}\n")
        _ = (package / "_native.abi3.so").write_text("stale")
        laid_out = {"thing/_native.abi3.so": "src/thing/_native.abi3.so"}
        return Staged(sources=[], packages=["thing"], laid_out=laid_out)

    monkeypatch.setattr(basedpython.build, "_stage", stage)
    monkeypatch.chdir(root)
    return root


def built_wheel(
    maturin: StandInMaturin,
    out: Path,
    monkeypatch: pytest.MonkeyPatch,
    **settings: str,
) -> tuple[str, dict[str, str]]:
    monkeypatch.setitem(sys.modules, "maturin", maturin)
    out.mkdir(exist_ok=True)
    options = {name.replace("_", "-"): value for name, value in settings.items()}
    name = basedpython.build.build_wheel(str(out), options)
    with zipfile.ZipFile(out / name) as archive:
        contents = {entry: archive.read(entry).decode() for entry in archive.namelist()}
    return name, contents


@pytest.mark.usefixtures("extension_project")
def test_an_extension_is_lowered_for_the_python_its_wheel_is_for(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    out = tmp_path / "out"
    for tag, version in (
        ("cp313-cp313-macosx_11_0_arm64", "3.13"),
        ("cp314-cp314t-macosx_11_0_arm64", "3.14"),
        ("cp310-abi3-macosx_11_0_arm64", None),
        ("py3-none-macosx_11_0_arm64", None),
    ):
        maturin = StandInMaturin(tag)
        name, contents = built_wheel(maturin, out, monkeypatch, build_args="--locked")
        assert name == f"thing-1.0.0-{tag}.whl"
        # the build of the extension in the sources is left out
        assert contents == {"thing/__init__.py": f"LOWERED = {version!r}\n"}
        assert maturin.settings == [{"build-args": "--locked"}] * 2
        assert maturin.toolchains == [True]


@pytest.mark.usefixtures("extension_project")
def test_an_extension_is_not_built_for_a_python_it_was_not_compiled_for(
    monkeypatch: pytest.MonkeyPatch,
):
    table = {"module-name": "thing._native"}
    for tag, refused in (
        ("cp313-cp313-macosx_11_0_arm64", "run the build with the python"),
        ("cp310-abi3-macosx_11_0_arm64", "leave `python-version` out"),
    ):
        monkeypatch.setitem(sys.modules, "maturin", StandInMaturin(tag))
        with reports(refused):
            _ = _MaturinPackager(Path.cwd(), table, "3.12", {"python-version": "3.12"})
    maturin = StandInMaturin("cp313-cp313-macosx_11_0_arm64")
    monkeypatch.setitem(sys.modules, "maturin", maturin)
    packager = _MaturinPackager(Path.cwd(), table, "3.13", {"python-version": "3.13"})
    assert packager.lowered_for == "3.13"
    # the setting is this backend's own
    assert maturin.settings == [None]


def test_a_wheel_other_than_the_one_laid_out_is_refused(
    tmp_path: Path, extension_project: Path, monkeypatch: pytest.MonkeyPatch
):
    out = tmp_path / "out"
    tag = "cp313-cp313-macosx_11_0_arm64"
    with reports("was not lowered for"):
        other = StandInMaturin(tag, "cp314-cp314-macosx_11_0_arm64")
        _ = built_wheel(other, out, monkeypatch)
    assert list(out.iterdir()) == []

    stage = basedpython.build._stage

    def stage_with_a_file_dropped(staging: Path, version: str | None = None) -> Staged:
        built = stage(staging, version)
        (staging / "thing" / "dropped.txt").touch()
        return built

    monkeypatch.setattr(basedpython.build, "_stage", stage_with_a_file_dropped)
    with reports("left `thing/dropped.txt` out"):
        _ = built_wheel(StandInMaturin(tag), out, monkeypatch)
    assert list(out.iterdir()) == []


def test_a_maturin_table_without_a_module_name_is_reported():
    with reports("no `module-name`"):
        _ = _maturin_table({"tool": {"maturin": {"bindings": "pyo3"}}})


def test_a_build_of_the_extension_is_told_by_its_name_and_place():
    for path in (
        "thing/_native.so",
        "thing/_native.abi3.so",
        "thing/_native.cpython-314-darwin.so",
        "thing/_native.cp314-win_amd64.pyd",
        "thing/_native.pdb",
        "thing/lib_native.dylib",
        "thing/_native.abi3.so.dSYM/Contents/Info.plist",
    ):
        assert _is_extension_artifact(path, EXTENSION), path
    for path in (
        "thing/_native.pyi",
        "thing/_native.byi",
        "thing/_natively.so",
        "thing/_other.abi3.so",
        "thing/sub/_native.abi3.so",
        "_native.abi3.so",
    ):
        assert not _is_extension_artifact(path, EXTENSION), path
    # `maturin` puts a module of one name in the package of that name
    assert _is_extension_artifact("thing/thing.abi3.so", {"module-name": "thing"})


def test_a_build_of_the_extension_in_the_sources_is_found_where_it_is_kept():
    built = Staged(
        sources=[],
        packages=["thing"],
        laid_out={
            "thing/__init__.py": "src/thing/__init__.by",
            "thing/_native.abi3.so": "src/thing/_native.abi3.so",
        },
    )
    assert _prebuilt_extensions(EXTENSION, built) == {
        "thing/_native.abi3.so": "src/thing/_native.abi3.so"
    }


def test_a_source_distribution_that_could_not_compile_the_extension_is_reported(
    tmp_path: Path,
):
    root = tmp_path / "project"
    crates = {
        "native": f'{CRATE}[dependencies]\nshared = {{ path = "../shared" }}\n',
        "shared": f'{CRATE}[dependencies]\nnative = {{ path = "../native" }}\n',
    }
    for name, manifest in crates.items():
        (root / name).mkdir(parents=True)
        _ = (root / name / "Cargo.toml").write_text(manifest)
    carried = ["native/Cargo.toml", "shared/Cargo.toml"]
    _check_crate_is_carried(root, EXTENSION, carried)
    with reports("compiled from `native/Cargo.toml`, which"):
        _check_crate_is_carried(root, EXTENSION, carried[1:])
    with reports("compiled from `shared/Cargo.toml`, which"):
        _check_crate_is_carried(root, EXTENSION, carried[:1])

    _ = (root / "release.toml").write_text("")
    configured = {**EXTENSION, "config": ["release.toml", "build.jobs = 1"]}
    _check_crate_is_carried(root, configured, [*carried, "release.toml"])
    with reports("compiled from `release.toml`, which"):
        _check_crate_is_carried(root, configured, carried)

    outside = tmp_path / "outside"
    outside.mkdir()
    _ = (outside / "Cargo.toml").write_text(CRATE)
    _ = (root / "native" / "Cargo.toml").write_text(
        f'{CRATE}[target."cfg(unix)".dependencies]\nx = {{ path = "../../outside" }}\n'
    )
    with reports("outside the project"):
        _check_crate_is_carried(root, EXTENSION, carried)


def build_wheel_fixture(directory: Path) -> Path:
    """A minimal but valid wheel, tagged generically."""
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
