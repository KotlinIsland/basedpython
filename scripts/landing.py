#!/usr/bin/env -S uv run --script
"""Run every check a change has to pass before it lands, and remember which ones did.

    BY_HAWK_DIR=<directory holding cargo-hawk> uv run scripts/landing.py
    uv run scripts/landing.py --clean

a pass is recorded against the git tree it ran on, in the repository's git directory, so a
second run on the same tree picks up where the first stopped, however it stopped, and any
change to the tree starts over. the tree has to be clean, and each check has to leave it so

the light checks run together, then the heavy ones one after another. a test that fails is
run again alone and falls in one of three groups: known to fail here, listed with a reason
in `known_test_failures.toml`; passes alone; or fails alone, the only one that fails the run

`--clean` deletes the build output of this checkout and does nothing else
"""

# /// script
# requires-python = ">=3.12"
# dependencies = []
# ///

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
from collections.abc import Callable, Sequence
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
KNOWN_FAILURES = ROOT / "scripts/known_test_failures.toml"
CI = ROOT / ".github/workflows/ci.yaml"

TREE = "HEAD^{tree}"

# what a build of this workspace leaves behind, each named in full
BUILD_OUTPUT = ("debug", "hawk", "doc", "tmp", "aarch64-apple-darwin")

TEST_ENVIRONMENT = {
    "CARGO_PROFILE_DEV_OPT_LEVEL": "1",
    "CARGO_PROFILE_DEV_LTO": "off",
    "CARGO_PROFILE_DEV_DEBUG": "line-tables-only",
    "INSTA_FORCE_PASS": "1",
    "INSTA_UPDATE": "always",
    "MDTEST_UPDATE_SNAPSHOTS": "1",
}
# what some tests need the python they run to have, and pass without having run otherwise
TESTS_IMPORT = ("pytest", "xdist", "coverage", "django")
LACKS = """
import importlib.util, sys
print(*[name for name in sys.argv[1:] if importlib.util.find_spec(name) is None])
"""

# past this many the build is broken rather than the machine busy
MOST_RUN_ALONE = 40


class Refused(Exception):
    """The run cannot start, or cannot go on, for a reason that is not a failed check."""


@dataclass(frozen=True)
class Verdict:
    passed: bool
    said: list[str] = field(default_factory=list)


@dataclass(frozen=True)
class Check:
    """One thing that has to pass, and how its exit status and log are read."""

    name: str
    command: Sequence[str]
    heavy: bool = False
    environment: dict[str, str] = field(default_factory=dict)
    judge: Callable[[int, str], Verdict] = lambda code, _: Verdict(code == 0)


def git(root: Path, *arguments: str) -> str:
    return subprocess.run(
        ["git", *arguments], cwd=root, check=True, capture_output=True, text=True
    ).stdout.rstrip("\n")


def pending_snapshots(root: Path) -> list[str]:
    return [
        str(path.relative_to(root))
        for pattern in ("*.pending-snap", "*.snap.new")
        for path in (root / "crates").rglob(pattern)
    ]


def disturbed(root: Path, tree: str) -> list[str]:
    """What stops the checkout from being exactly `tree`, if anything does."""
    problems = git(root, "status", "--porcelain").splitlines()
    problems += [f"pending snapshot {path}" for path in pending_snapshots(root)]
    if git(root, "rev-parse", TREE) != tree:
        problems.append("HEAD moved to another tree")
    return problems


def execute(root: Path, check: Check, log: Path) -> int:
    with log.open("wb") as out:
        return subprocess.run(
            check.command,
            cwd=root,
            env=os.environ | {"CARGO_TERM_COLOR": "never"} | check.environment,
            stdin=subprocess.DEVNULL,
            stdout=out,
            stderr=subprocess.STDOUT,
        ).returncode


def perform(root: Path, tree: str, state: Path, check: Check) -> bool:
    """Run one check unless this tree has passed it, and print how it went."""
    record = state / f"{check.name}.json"
    log = state / f"{check.name}.log"
    if record.is_file():
        earlier = json.loads(record.read_text(encoding="utf-8"))
        report("skipped", check.name, "passed on this tree already", earlier["said"])
        return True

    if log.is_file():
        # what an earlier run failed on is still worth reading after this one
        _ = log.replace(state / f"{check.name}.previous.log")
    started = time.monotonic()
    code = execute(root, check, log)
    verdict = check.judge(code, log.read_text(errors="backslashreplace"))
    if problems := disturbed(root, tree):
        said = [*verdict.said, "the checkout changed while it ran:", *problems]
        verdict = Verdict(False, said)
    if verdict.passed:
        # moved into place whole, so a run that dies here leaves no pass behind
        unfinished = record.with_suffix(".unfinished")
        _ = unfinished.write_text(json.dumps({"said": verdict.said}))
        _ = unfinished.replace(record)
    minutes, seconds = divmod(round(time.monotonic() - started), 60)
    took = f"{minutes}m{seconds:02}s"
    if verdict.passed:
        report("ok", check.name, took, verdict.said)
    else:
        report("FAILED", check.name, f"{took}, exit {code}, {log}", verdict.said)
    return verdict.passed


def report(outcome: str, name: str, detail: str, said: list[str]):
    print(f"{outcome:<8}{name}  ({detail})", *said, sep="\n          ", flush=True)


def land(root: Path, state: Path, checks: Sequence[Check]) -> list[str]:
    """Run the checks, and return the names of those the tree has not passed."""
    tree = git(root, "rev-parse", TREE)
    if problems := disturbed(root, tree):
        raise Refused("\n  ".join(["the checkout is not clean:", *problems]))
    state = state / tree
    state.mkdir(parents=True, exist_ok=True)
    waiting = [check.name for check in checks]

    light = [check for check in checks if not check.heavy]
    with ThreadPoolExecutor(max(len(light), 1)) as pool:
        running = {pool.submit(perform, root, tree, state, c): c.name for c in light}
        for done in as_completed(running):
            if done.result():
                waiting.remove(running[done])
    for check in checks:
        if check.heavy:
            # whatever ran next would be recorded against a tree it did not run on
            if disturbed(root, tree):
                raise Refused("the checkout changed, so the checks left were not run")
            if perform(root, tree, state, check):
                waiting.remove(check.name)
    return waiting


# ── reading a test run ──────────────────────────────────────────────────────────────

SUMMARY = re.compile(
    r"^ +Summary \[[^]]*\] (\d+)(?:/(\d+))? tests? run: (.*)$", re.MULTILINE
)
RESULT = re.compile(
    r"^ +([A-Z][A-Z0-9/+ -]*?) +\[ *[\d.]+s\] +(?:\( *\d+/\d+\) +)?(\S+) (\S.*)$",
    re.MULTILINE,
)
PASSES = {"PASS", "LEAK"}

type Test = tuple[str, str]
"""The id of a test binary, and the name of a test in it."""


@dataclass(frozen=True)
class TestRun:
    """What nextest's log says happened, refusing one that does not add up."""

    ran: int
    passed: set[Test]
    failed: list[Test]

    @staticmethod
    def read(code: int, log: str) -> TestRun | str:
        """The run, or why its log is no evidence of one."""
        summaries = list(SUMMARY.finditer(log))
        if len(summaries) != 1:
            return f"no tests ran: the log has {len(summaries)} nextest summaries"
        total, outcome = summaries[0][2], summaries[0][3]
        ran = int(summaries[0][1])
        if ran == 0:
            return "no tests ran: nextest counted 0"
        if total is not None and int(total) != ran:
            return f"the run stopped after {ran} of {total} tests"
        counted = re.search(r"(\d+) passed", outcome)
        failures = ran - (int(counted[1]) if counted else 0)
        # nextest exits with 100 when tests failed, and with something else when it broke
        if code != (100 if failures else 0):
            return f"nextest exited with {code} after {failures} failures"
        results: dict[Test, bool] = {
            (binary, test): status in PASSES
            for status, binary, test in RESULT.findall(log)
        }
        failed = sorted(test for test, passed in results.items() if not passed)
        if len(failed) != failures:
            return f"nextest counted {failures} failures and named {len(failed)}"
        return TestRun(ran, {t for t, passed in results.items() if passed}, failed)


def known_failures(path: Path) -> dict[Test, str]:
    entries = tomllib.loads(path.read_text(encoding="utf-8"))["failure"]
    return {(entry["binary"], entry["test"]): entry["reason"] for entry in entries}


def judge_tests(
    code: int,
    log: str,
    known: dict[Test, str],
    passes_alone: Callable[[Test], bool],
    *,
    whole_suite: bool,
) -> Verdict:
    """Sort the failures of a test run into the three groups."""
    run = TestRun.read(code, log)
    if isinstance(run, str):
        return Verdict(False, [run])
    said = [f"{run.ran} tests, {len(run.failed)} failed"]
    if len(run.failed) > MOST_RUN_ALONE:
        return Verdict(False, [*said, "too many to run each of them alone"])

    real = False
    for test in run.failed:
        alone = passes_alone(test)
        name = " ".join(test)
        if alone:
            said.append(f"passes alone: {name}")
        elif test in known:
            said.append(f"known to fail here: {name}: {known[test]}")
        else:
            real = True
            said.append(f"FAILS ALONE: {name}")
        if alone and test in known:
            said.append("  it is listed as a known failure: take it off")
    for test in known:
        if test in run.passed:
            said.append(f"passed, so is no known failure: take off {' '.join(test)}")
        elif whole_suite and test not in run.failed:
            said.append(f"listed as a known failure and did not run: {' '.join(test)}")
    return Verdict(not real, said)


# ── the checks ──────────────────────────────────────────────────────────────────────


def nextest(filterset: str) -> list[str]:
    # always the whole workspace and never `-p`, which selects other features and so
    # builds the same crates over again
    return [
        *("cargo", "nextest", "run", "--workspace", "--no-fail-fast"),
        *("--status-level", "pass", "--final-status-level", "fail", "-E", filterset),
    ]


def exactly(test: Test) -> str:
    binary, name = (re.sub(r"([\\),])", r"\\\1", part) for part in test)
    return f"binary_id(={binary}) & test(={name})"


def tests(
    name: str,
    filterset: str,
    python: str,
    state: Path,
    scratch: Path,
    *,
    whole_suite: bool,
) -> Check:
    found = shutil.which(python)
    if found is None:
        raise Refused(f"{python} is not on the PATH")
    missing = subprocess.run(
        [found, "-c", LACKS, *TESTS_IMPORT], check=True, capture_output=True, text=True
    ).stdout.strip()
    temporary = scratch / name
    temporary.mkdir()
    environment = TEST_ENVIRONMENT | {
        "PYTHON": str(Path(found).resolve()),
        "TMPDIR": str(temporary),
        "CARGO_TERM_COLOR": "never",
    }

    def passes_alone(test: Test) -> bool:
        again = subprocess.run(
            nextest(exactly(test)),
            cwd=ROOT,
            env=os.environ | environment,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
        said = again.stdout.decode(errors="replace")
        run = TestRun.read(again.returncode, said)
        passed = isinstance(run, TestRun) and run.passed == {test}
        if not passed:
            with (state / git(ROOT, "rev-parse", TREE) / f"{name}.alone.log").open(
                "a", encoding="utf-8"
            ) as log:
                _ = log.write(said)
        return passed

    def judge(code: int, log: str) -> Verdict:
        known = known_failures(KNOWN_FAILURES)
        verdict = judge_tests(code, log, known, passes_alone, whole_suite=whole_suite)
        if missing and whole_suite:
            verdict.said.append(f"tests that need {missing} skipped: {python} has none")
        return verdict

    return Check(name, nextest(filterset), True, environment, judge)


def from_ci(name: str) -> str:
    """The value ci gives a variable, which has to be written there once."""
    pattern = re.compile(rf'^ +{name}: "?([\w.]+)"?$', re.MULTILINE)
    values = pattern.findall(CI.read_text(encoding="utf-8"))
    if len(values) != 1:
        raise Refused(f"{CI} sets {name} {len(values)} times rather than once")
    return str(values[0])


def hawk() -> Check:
    version = from_ci("HAWK_VERSION")
    directory = os.environ.get("BY_HAWK_DIR")
    path = os.environ["PATH"]
    if directory is not None:
        path = directory + os.pathsep + path
    program = shutil.which("cargo-hawk", path=path)
    found = "it is not on the PATH"
    if program is not None:
        asked = subprocess.run([program, "--version"], capture_output=True, text=True)
        found = f"{program} is {asked.stdout.strip()}"
    if found.split()[-1] != version:
        raise Refused(
            f"ci runs cargo-hawk {version}, and {found}\n  set BY_HAWK_DIR to the directory"
            " holding the `cargo-hawk` of\n"
            f"  https://github.com/astral-sh/hawk/releases/tag/{version}"
        )

    def judge(code: int, log: str) -> Verdict:
        lines = [line.strip() for line in log.splitlines()]
        return Verdict(code == 0, [s for s in lines if s.startswith("hawk::")])

    return Check(
        "hawk",
        [
            *("cargo", f"+{from_ci('RUSTUP_TOOLCHAIN')}", "hawk", "check"),
            *("--target-dir", "target/hawk"),
            *("-D", "warnings", "-W", "hawk::dead_public"),
        ],
        True,
        {"PATH": path},
        judge,
    )


def checks(state: Path, scratch: Path) -> list[Check]:
    """Every check, the quickest to fail first."""
    dev = ("uv", "run", "--only-dev", "--locked")
    native = ("by_build", "by_ir", "by_irbuild", "by_opt", "by_codegen_c", "by_rt")
    metadata = "cargo metadata --locked --format-version 1 > /dev/null"
    return [
        Check("fmt", ["cargo", "fmt", "--all", "--check"]),
        Check("shear", [*dev, "cargo", "shear", "--deny-warnings"]),
        Check("lock-file", ["sh", "-c", f"cd crates/basedpython && {metadata}"]),
        Check(
            "clippy",
            [
                *("cargo", "clippy", "-q", "--workspace"),
                *("--all-targets", "--all-features"),
            ],
            True,
            {"CARGO_BUILD_WARNINGS": "deny"},
        ),
        hawk(),
        tests(
            "suite-3.13",
            "not binary(=file_watching)",
            "python3.13",
            state,
            scratch,
            whole_suite=True,
        ),
        tests(
            "native-3.14",
            " + ".join(f"package(={crate})" for crate in native),
            "python3.14",
            state,
            scratch,
            whole_suite=False,
        ),
        Check(
            "cargo-doc",
            [
                *(*dev, "prek", "run", "cargo-doc"),
                *("--stage", "manual", "--all-files"),
            ],
            True,
            # prek locks its home for as long as a hook runs, and every commit on the machine
            # waits for that lock
            {"PREK_HOME": str(state / "prek")},
            # prek also exits with 0 when it finds nothing to run the hook on
            judge=lambda code, log: Verdict(code == 0 and "Passed" in log),
        ),
        Check(
            "generate-all",
            ["cargo", "run", "-q", "-p", "ruff_dev", "--", "generate-all"],
            True,
        ),
    ]


def clean(root: Path, target: Path):
    """Delete the build output of the checkout at `root`, where that is what `target` is."""
    if target.resolve() != root.resolve() / "target":
        raise Refused(f"cargo builds into {target}, which is not in this checkout")
    for name in BUILD_OUTPUT:
        directory = target / name
        if directory.is_symlink():
            raise Refused(f"{directory} is a link to somewhere else")
        if directory.is_dir():
            print(f"deleting {directory}", flush=True)
            shutil.rmtree(directory)


def target_directory(root: Path) -> Path:
    asked = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=root,
        check=True,
        capture_output=True,
    )
    return Path(json.loads(asked.stdout)["target_directory"])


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
    _ = parser.add_argument(
        "--clean", action="store_true", help="delete this checkout's build output"
    )
    args = parser.parse_args()
    try:
        if args.clean:
            clean(ROOT, target_directory(ROOT))
            return 0
        common = git(ROOT, "rev-parse", "--path-format=absolute", "--git-common-dir")
        # the tests get a directory of their own, which spotlight is kept out of: its
        # indexing and finder's `.DS_Store` files both reach into a shared one
        with tempfile.TemporaryDirectory(
            prefix="by-land-", ignore_cleanup_errors=True
        ) as temporary:
            scratch = Path(temporary).resolve()
            (scratch / ".metadata_never_index").touch()
            state = Path(common) / "by-landing"
            failed = land(ROOT, state, checks(state, scratch))
    except Refused as why:
        print(f"refused: {why}", file=sys.stderr)
        return 2
    commit = git(ROOT, "rev-parse", "--short", "HEAD")
    if failed:
        print(f"\n{commit} is not verified, over {', '.join(failed)}")
        return 1
    print(
        f"\n{commit} passed every check: `mark-verified.sh` is justified once it is reviewed"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
