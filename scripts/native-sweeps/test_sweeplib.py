"""tests for when a native sweep may call itself finished

run with::

    uv run --no-project --with pytest pytest scripts/native-sweeps/test_sweeplib.py

a sweep whose compiler does nothing writes a row for every module all the same, so what
is tested is that such a run is refused rather than marked complete. the compilers are
shell scripts, which is enough for a rung that reads files without importing them
"""

# /// script
# requires-python = ">=3.11"
# dependencies = ["pytest"]
# ///

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

SWEEPS = Path(__file__).resolve().parent
MODULES = ["bisect.py", "json/scanner.py"]

# answers `--version`, then fails on everything it is asked to compile
BROKEN = """#!/bin/sh
[ "$1" = --version ]
"""
# `compile SOURCE -o o`, leaving the report and the C a real compiler would
WORKING = """#!/bin/sh
[ "$1" = --version ] && exit 0
out="o/$(dirname "$2")"
mkdir -p "$out"
echo "int m;" > "$out/m.c"
echo "1 compiled, 0 left interpreted" > "$out/m.annotated"
"""


# written once for the whole file: macos scans a new program before it first runs, which
# takes a loaded machine a minute
@pytest.fixture(scope="module")
def compilers(tmp_path_factory: pytest.TempPathFactory) -> Path:
    directory = tmp_path_factory.mktemp("compilers")
    for name, text in ("broken", BROKEN), ("working", WORKING):
        _ = (directory / name).write_text(text)
        (directory / name).chmod(0o755)
    _ = (directory / "not-a-program").write_text("")
    return directory


def sweep(
    rung: str, scratch: Path, *compilers: Path | str, python: str = sys.executable
) -> tuple[subprocess.CompletedProcess[str], Path]:
    out = scratch / "out.tsv"
    result = subprocess.run(
        ["bash", SWEEPS / rung, scratch, *compilers, python, out, *MODULES],
        capture_output=True,
        text=True,
    )
    return result, Path(f"{out}.complete")


@pytest.mark.parametrize("rung", ["isoimport.sh", "fntwin.sh", "census.sh"])
def test_a_compiler_that_fails_on_everything_does_not_complete(
    rung: str, compilers: Path, tmp_path: Path
):
    result, marker = sweep(rung, tmp_path, compilers / "broken")
    assert result.returncode == 1
    assert "exercised none of the 2 modules" in result.stderr
    assert not marker.exists()


@pytest.mark.parametrize("compiler", ["missing", "relative", "not-a-program"])
def test_a_compiler_that_cannot_run_is_refused_before_anything_is_written(
    compiler: str, compilers: Path, tmp_path: Path
):
    by = compilers / compiler
    if compiler == "relative":
        # climbs past the root, so it names the same file from any directory this deep
        by = "../" * 40 + str(compilers / "working").lstrip("/")
    previous = tmp_path / "out.tsv"
    _ = previous.write_text("an earlier run\n")
    result, marker = sweep("census.sh", tmp_path, by)
    assert result.returncode == 1
    assert "the compiler cannot be run" in result.stderr
    assert previous.read_text() == "an earlier run\n"
    assert not marker.exists()


def test_an_interpreter_that_cannot_run_is_refused(compilers: Path, tmp_path: Path):
    result, marker = sweep(
        "census.sh", tmp_path, compilers / "working", python="/no/such/python"
    )
    assert result.returncode == 1
    assert "the interpreter cannot be run" in result.stderr
    assert not marker.exists()


def test_a_compiler_that_writes_something_completes(compilers: Path, tmp_path: Path):
    result, marker = sweep("census.sh", tmp_path, compilers / "working")
    assert result.returncode == 0, result.stderr
    assert "modules\t2\n" in marker.read_text()


def test_two_compilers_are_compared_only_where_both_wrote_something(
    compilers: Path, tmp_path: Path
):
    working, broken = compilers / "working", compilers / "broken"
    result, marker = sweep("cdiff.sh", tmp_path, working, working)
    assert result.returncode == 0, result.stderr
    assert marker.exists()
    result, marker = sweep("cdiff.sh", tmp_path, working, broken)
    assert result.returncode == 1
    assert "a-only 2" in result.stderr
    assert not marker.exists()


@pytest.mark.parametrize(
    ("rows", "completes"),
    [
        (["a\ttimed-out", "b\timport-failed\tImportError"], False),
        (["a\tnothing-to-probe", "b\tfailed[1]\tImportError"], False),
        # a verdict the library has not been told about counts for nothing
        (["a\tnovel", "b\tno-artifact"], False),
        (["a\tno-artifact", "b\tsame\t"], True),
        (["a\tno-artifact", "b\tDIED\tinterpreted[0]\tcompiled[139]"], True),
        # the detail under a verdict is not a verdict
        (["a\ttimed-out", "b\ttimed-out", "b\t| same"], False),
    ],
)
def test_one_exercised_module_is_what_completes_a_run(
    rows: list[str], completes: bool, tmp_path: Path
):
    script = f"""
        . "{SWEEPS}/sweeplib.sh"
        sweep_begin test "$PY" || exit 2
        cat > "$OUT"; echo 2 > "$OUT.walked"
        sweep_end
    """
    environment = os.environ | {
        "SP": str(tmp_path),
        "OUT": str(tmp_path / "out.tsv"),
        "PY": sys.executable,
    }
    result = subprocess.run(
        ["bash", "-c", script],
        env=environment,
        input="\n".join(rows) + "\n",
        capture_output=True,
        text=True,
    )
    assert result.returncode == (0 if completes else 1), result.stderr
    assert (tmp_path / "out.tsv.complete").exists() == completes
