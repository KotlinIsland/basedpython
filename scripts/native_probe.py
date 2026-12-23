#!/usr/bin/env -S uv run --script
"""Ask a small program the same question interpreted and compiled, and diff the answers.

    uv run scripts/native_probe.py DIR --by target/debug/by
    uv run scripts/native_probe.py DIR --by base/by --by new/by --python python3.13 --python python3.14

`DIR` holds a `probe.py` and what it imports: a project, if there is a `pyproject.toml`,
or loose modules, which are the `.py` and `.by` files beside the probe. everything but the
probe is compiled by each `by` for each python, in a copy, so nothing is written to `DIR`

the probe then runs twice, in a process each: over the tree `by compile` wrote, and over
the same tree without its extensions. its standard output and exit status are compared. a
leg that is killed, by a signal or by the time limit, agrees with nothing

a probe that never reaches compiled code passes exactly as a correct one does, so what was
imported from an extension is listed, beside what was not, and a run without one fails. a
function the compiler left to python answers from inside an extension all the same: `by
compile --annotate` says which those are
"""

# /// script
# requires-python = ">=3.12"
# dependencies = []
# ///

from __future__ import annotations

import argparse
import contextlib
import difflib
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass
from itertools import product
from pathlib import Path
from typing import cast, override

PROBE = "probe.py"
# each one runs a compiler, a C compiler and two pythons
AT_ONCE = 3
COMPILE_SECONDS = 900

# runs the probe as `python probe.py` would, then writes down which modules of its own
# tree came from an extension and which from python. a leg that is killed writes nothing
LEG = f"""
def _by_leg():
    import atexit, json, os, sys
    from importlib.machinery import EXTENSION_SUFFIXES
    root, report = os.getcwd(), os.environ.pop("BY_PROBE_REPORT")
    def write():
        files = [(n, getattr(m, "__file__", None) or "") for n, m in list(sys.modules.items())]
        ours = {{n: f.endswith(tuple(EXTENSION_SUFFIXES)) for n, f in sorted(files)
            if f.startswith(root + os.sep) and n != "__main__"}}
        with open(report, "w") as out:
            json.dump(ours, out)
    atexit.register(write)
    sys.path[0] = root
    sys.argv = ["{PROBE}"]
    globals()["__file__"] = os.path.join(root, "{PROBE}")
    with open(__file__, "rb") as probe:
        return compile(probe.read(), __file__, "exec")
exec(_by_leg())
"""


@dataclass(frozen=True)
class Ended:
    """How a process ended, and what it wrote."""

    code: int | None
    """The exit status, negative for a signal, or `None` when it ran out of time."""

    stdout: str
    stderr: str

    @property
    def killed(self) -> bool:
        return self.code is None or self.code < 0

    @override
    def __str__(self) -> str:
        if self.code is None:
            return "ran out of time"
        if self.code < 0:
            return f"killed by {signal.Signals(-self.code).name}"
        return f"exit {self.code}"


def run(command: list[str], cwd: Path, env: dict[str, str], seconds: float) -> Ended:
    """Run a command to its end, or to the time limit, along with whatever it started."""
    # files rather than pipes: a process the command leaves behind holds a pipe open
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        process = subprocess.Popen(
            command,
            cwd=cwd,
            env=os.environ | env,
            stdin=subprocess.DEVNULL,
            stdout=out,
            stderr=err,
            start_new_session=True,
        )
        try:
            code = process.wait(seconds)
        except subprocess.TimeoutExpired:
            code = None
        with contextlib.suppress(ProcessLookupError, PermissionError):
            os.killpg(process.pid, signal.SIGKILL)
        _ = process.wait()
        _ = out.seek(0), err.seek(0)
        return Ended(
            code,
            out.read().decode(errors="backslashreplace"),
            err.read().decode(errors="backslashreplace"),
        )


def stage(source: Path, to: Path, version: str) -> list[str]:
    """Copy what is to be compiled, and return what to name on the command line."""
    if (source / "pyproject.toml").is_file():

        def skipped(directory: str, names: list[str]) -> set[str]:
            skip = {"__pycache__", ".DS_Store"}
            if Path(directory) == source:
                skip.add(PROBE)
            return skip.intersection(names)

        _ = shutil.copytree(source, to, ignore=skipped)
        return []

    to.mkdir()
    modules = [
        path.name
        for path in sorted(source.iterdir())
        if path.suffix in {".py", ".by"} and path.name != PROBE
    ]
    for name in modules:
        _ = shutil.copy(source / name, to / name)
    _ = (to / "pyproject.toml").write_text(
        f'[project]\nname = "probed"\nversion = "0"\nrequires-python = ">={version}"\n'
        # without a table of its own it would take the settings of a project above it
        "[tool.ty]\n"
    )
    return modules


def extensions(tree: Path) -> list[Path]:
    return [p for p in tree.rglob("*") if p.suffix in {".so", ".pyd"}]


def probe(
    source: Path, by: Path, python: Path, scratch: Path, seconds: float
) -> tuple[bool, list[str]]:
    """Compile and run one combination: whether the legs agreed, and what to say."""
    asked = run(
        [str(python), "-c", "import sys; print('%d.%d' % sys.version_info[:2])"],
        scratch,
        {},
        seconds,
    )
    if asked.code != 0:
        return False, [f"NO PYTHON ({asked})"]

    modules = stage(source, scratch / "source", asked.stdout.strip())
    compiled, interpreted = scratch / "compiled", scratch / "interpreted"
    built = run(
        [str(by), "compile", *modules, "-o", str(compiled)],
        scratch / "source",
        {"PYTHON": str(python)},
        COMPILE_SECONDS,
    )
    if built.code != 0:
        tail = (built.stdout + built.stderr).splitlines()[-20:]
        return False, [f"DID NOT COMPILE ({built})", *tail]
    if not extensions(compiled):
        return False, ["DID NOT COMPILE (no extension was written)"]

    _ = shutil.copytree(compiled, interpreted)
    for extension in extensions(interpreted):
        extension.unlink()

    ended: dict[Path, Ended] = {}
    # each module of the program's own, and whether it came from an extension
    imported: dict[str, bool] = {}
    for tree in (interpreted, compiled):
        _ = shutil.copy(source / PROBE, tree / PROBE)
        report = scratch / f"{tree.name}.json"
        ended[tree] = run(
            [str(python), "-c", LEG],
            tree,
            # a set's order is otherwise a difference between any two processes
            {"BY_PROBE_REPORT": str(report), "PYTHONHASHSEED": "0"},
            seconds,
        )
        imported = (
            cast("dict[str, bool]", json.loads(report.read_text(encoding="utf-8")))
            if report.is_file()
            else {}
        )

    twin, native = ended[interpreted], ended[compiled]
    native_modules = [name for name, extension in imported.items() if extension]
    python_modules = [name for name, extension in imported.items() if not extension]
    said = f"from an extension: {', '.join(native_modules) or 'nothing'}"
    if python_modules:
        said += f"; from python: {', '.join(python_modules)}"
    if twin.killed or native.killed:
        return False, [
            f"KILLED, interpreted {twin}, compiled {native}; {said}",
            *(twin if twin.killed else native).stderr.splitlines()[-20:],
        ]
    if (twin.code, twin.stdout) != (native.code, native.stdout):
        return False, [
            f"DIFFERS, interpreted {twin}, compiled {native}; {said}",
            *difflib.unified_diff(
                twin.stdout.splitlines(),
                native.stdout.splitlines(),
                "interpreted",
                "compiled",
                lineterm="",
            ),
            *native.stderr.splitlines()[-20:],
        ]
    if not native_modules:
        return False, [f"PROVED NOTHING, both {native}; {said}"]
    # what a probe raised is on standard error, which is not compared
    raised = [
        f"{name}: {line}"
        for name, leg in (("interpreted", twin), ("compiled", native))
        if leg.code != 0
        for line in leg.stderr.splitlines()[-1:]
    ]
    return True, [f"agrees, both {native}; {said}", *raised]


def executable(name: str) -> Path:
    found = shutil.which(name)
    if found is None:
        raise argparse.ArgumentTypeError(f"`{name}` is not a program")
    # not resolved: a virtual environment's python is a link to one without its packages
    return Path(found).absolute()


def leave_environment():
    """Drop the virtual environment `uv run` made for this script, which `by` would take for
    the project's own and prefer to the python it is given."""
    environment = os.environ.pop("VIRTUAL_ENV", None)
    if environment is not None:
        entries = os.environ["PATH"].split(os.pathsep)
        inside = str(Path(environment) / "bin")
        os.environ["PATH"] = os.pathsep.join(e for e in entries if e != inside)


def main() -> int:
    leave_environment()
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
        allow_abbrev=False,
    )
    _ = parser.add_argument("directory", type=Path)
    _ = parser.add_argument("--by", type=executable, action="append", required=True)
    _ = parser.add_argument("--python", type=executable, action="append")
    _ = parser.add_argument(
        "--timeout", type=float, default=120, help="seconds each leg may run"
    )
    args = parser.parse_args()
    source = cast("Path", args.directory).resolve()
    by, python = cast("list[Path]", args.by), cast("list[Path] | None", args.python)
    if not (source / PROBE).is_file():
        parser.error(f"{source} holds no {PROBE}")
    pythons = [executable("python3.13")] if python is None else python

    # a directory spotlight stays out of, or it indexes every tree written here
    root = Path(tempfile.mkdtemp(prefix="by-probe-")).resolve()
    (root / ".metadata_never_index").touch()

    failed = 0
    with ThreadPoolExecutor(AT_ONCE) as pool:
        running = {}
        for at, (compiler, interpreter) in enumerate(product(by, pythons)):
            scratch = root / str(at)
            scratch.mkdir()
            task = pool.submit(
                probe, source, compiler, interpreter, scratch, args.timeout
            )
            running[task] = f"{compiler} {interpreter.name}", scratch
        for done in as_completed(running):
            label, scratch = running[done]
            agreed, lines = done.result()
            print(f"{label}: {lines[0]}", *lines[1:], sep="\n    ", flush=True)
            if not agreed:
                failed += 1
                print(f"    kept in {scratch}", flush=True)
    if failed:
        print(f"{failed} of {len(running)} did not agree")
        return 1
    shutil.rmtree(root)
    return 0


if __name__ == "__main__":
    sys.exit(main())
