#!/usr/bin/env -S uv run --script
"""Run every check a change has to pass before it lands, and remember which ones did.

    BY_HAWK_DIR=<directory holding cargo-hawk> uv run scripts/landing.py
    uv run scripts/landing.py --no-rebase
    uv run scripts/landing.py --clean

a pass is recorded against the git tree it ran on, in the repository's git directory, so a
second run on the same tree picks up where the first stopped, however it stopped, and any
change to the tree starts over. the tree has to be clean, and each check has to leave it so

the light checks run together, then the heavy ones one after another. runs in other worktrees
of the repository take turns: one goes through all its heavy checks while the others wait, in
the order they got that far. a run that ends, however it ends, gives up its place

`main` takes a branch by fast-forward alone, and moves each time a run ahead lands. so a run
whose turn it is first rebases its branch onto `main`, where `main` has commits the branch
lacks, and then runs every check on the result, the light ones included, in that same turn. a
rebase that conflicts is undone, and the run gives up its turn and fails. the script moves no
branch but its own: `main` stays where it is, and nothing is pushed

`main` can still move while a run has its turn. the run says so when it ends, and the next one
rebases again. `--no-rebase` checks the branch as it is, and is what a detached HEAD or a
branch with a merge commit of its own needs

the suite type checks against real libraries too, django and pydantic among them. `uv` installs
each set as its lock file has it, over the network where its cache lacks one

a test that fails is run again alone and falls in one of three groups: known to fail here,
listed with a reason in `known_test_failures.toml`; passes alone; or fails alone, the only
one that fails the run

`--clean` deletes the build output of this checkout and does nothing else
"""

# /// script
# requires-python = ">=3.12"
# dependencies = []
# ///

from __future__ import annotations

import argparse
import fcntl
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
from collections.abc import Callable, Generator, Sequence
from concurrent.futures import ThreadPoolExecutor, as_completed
from contextlib import contextmanager, nullcontext, suppress
from dataclasses import dataclass, field
from pathlib import Path, PurePosixPath
from typing import Any, BinaryIO, TextIO

ROOT = Path(__file__).resolve().parent.parent
KNOWN_FAILURES = ROOT / "scripts/known_test_failures.toml"
CI = ROOT / ".github/workflows/ci.yaml"

TREE = "HEAD^{tree}"
MAIN = "refs/heads/main"

# what a build of this workspace leaves behind, each named in full
BUILD_OUTPUT = ("debug", "hawk", "doc", "tmp", "aarch64-apple-darwin")

TEST_ENVIRONMENT = {
    "CARGO_PROFILE_DEV_OPT_LEVEL": "1",
    "CARGO_PROFILE_DEV_LTO": "off",
    "CARGO_PROFILE_DEV_DEBUG": "line-tables-only",
    "INSTA_FORCE_PASS": "1",
    "INSTA_UPDATE": "always",
    "MDTEST_UPDATE_SNAPSHOTS": "1",
    # without it the mdtests that need a library installed pass and check nothing
    "MDTEST_EXTERNAL": "1",
}

# what an mdtest panics with where the libraries it needs could not be installed
NOT_INSTALLED = "Failed to setup in-memory virtual environment with dependencies"

# past this many the build is broken rather than the machine busy
MOST_RUN_ALONE = 40

# what a run is told to end with
ENDINGS = (signal.SIGTERM, signal.SIGHUP, signal.SIGINT)

# seconds between two looks at whether the runs ahead in the queue are done
LOOK_AGAIN = 10.0

# seconds a check has to stop what it started once it is told to end
GRACE = 30.0


class Refused(Exception):
    """The run cannot start, or cannot go on, for a reason that is not a failed check."""


class Rebased(Exception):
    """The branch was rebased, and the run has kept its turn to check the result."""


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
    # a run that waits asks this over and over, and a lock it took could fail a git beside it
    status = ("--no-optional-locks", "status", "--porcelain")
    problems = git(root, *status).splitlines()
    problems += [f"pending snapshot {path}" for path in pending_snapshots(root)]
    if git(root, "rev-parse", TREE) != tree:
        problems.append("HEAD moved to another tree")
    return problems


@contextmanager
def signals_held() -> Generator[None]:
    """Put off a signal to end until the block is done."""
    if threading.current_thread() is not threading.main_thread():
        # python handles signals in the main thread alone, so none interrupts this one
        yield
        return
    held: list[int] = []
    handlers = {number: signal.getsignal(number) for number in ENDINGS}
    handlers = {number: h for number, h in handlers.items() if callable(h)}
    for number in handlers:
        _ = signal.signal(number, lambda told, _: held.append(told))
    try:
        yield
    finally:
        for number, handler in handlers.items():
            _ = signal.signal(number, handler)
    for number in held:
        signal.raise_signal(number)


def execute(
    root: Path, command: Sequence[str], environment: dict[str, str], out: BinaryIO
) -> int:
    """Run a command to its end, and end it where this run is told to end before that."""
    process: subprocess.Popen[bytes] | None = None
    try:
        # a signal between the start of the process and the assignment would lose track of it
        with signals_held():
            process = subprocess.Popen(
                command,
                cwd=root,
                env=os.environ | {"CARGO_TERM_COLOR": "never"} | environment,
                stdin=subprocess.DEVNULL,
                stdout=out,
                stderr=subprocess.STDOUT,
            )
        return process.wait()
    except BaseException:
        if process is not None:
            end(process)
        raise


def end(process: subprocess.Popen[Any]):
    """Ask before killing, as nextest ends the tests it is running only when asked."""
    process.terminate()
    try:
        with suppress(subprocess.TimeoutExpired):
            _ = process.wait(GRACE)
    finally:
        process.kill()
        _ = process.wait()


def record_of(state: Path, check: Check) -> Path:
    """The file that says a tree passed the check, where it did."""
    return state / f"{check.name}.json"


def perform(root: Path, tree: str, state: Path, check: Check) -> bool:
    """Run one check unless this tree has passed it, and print how it went."""
    record = record_of(state, check)
    log = state / f"{check.name}.log"
    if record.is_file():
        earlier = json.loads(record.read_text(encoding="utf-8"))
        report("skipped", check.name, "passed on this tree already", earlier["said"])
        return True

    if log.is_file():
        # what an earlier run failed on is still worth reading after this one
        _ = log.replace(state / f"{check.name}.previous.log")
    started = time.monotonic()
    with log.open("wb") as out:
        code = execute(root, check.command, check.environment, out)
    verdict = check.judge(code, log.read_text(errors="backslashreplace"))
    if problems := disturbed(root, tree):
        said = [*verdict.said, "the checkout changed while it ran:", *problems]
        verdict = Verdict(False, said)
    if verdict.passed:
        # moved into place whole, so a run that dies here leaves no pass behind
        unfinished = record.with_suffix(".unfinished")
        _ = unfinished.write_text(json.dumps({"said": verdict.said}))
        _ = unfinished.replace(record)
    took = since(started)
    if verdict.passed:
        report("ok", check.name, took, verdict.said)
    else:
        report("FAILED", check.name, f"{took}, exit {code}, {log}", verdict.said)
    return verdict.passed


def report(outcome: str, name: str, detail: str, said: list[str]):
    print(f"{outcome:<8}{name}  ({detail})", *said, sep="\n          ", flush=True)


def since(started: float) -> str:
    minutes, seconds = divmod(round(time.monotonic() - started), 60)
    return f"{minutes}m{seconds:02}s"


# ── taking turns ────────────────────────────────────────────────────────────────────
#
# a run in the queue holds a lock on a numbered file, its ticket, and has its turn once no
# lower ticket is locked. the system drops the lock of a process however it ends, so a ticket
# nobody has locked is one a dead run left behind
#
# a run that is told to end stops its check first. one that is killed outright cannot, and the
# next run starts beside whatever that check still has running. a check is not given the lock
# to hold for itself, because a process it left behind would then block the queue for good
#
# a run that has rebased its branch becomes the script of the rebased tree, in the same process
# and holding the same lock. its ticket is left for the next run to delete
#
# the directory of the queue has to stay while any run is using it: runs that no longer share
# it no longer take turns


@contextmanager
def changing(queue: Path) -> Generator[None]:
    """Keep every other run from reading or changing the queue."""
    with (queue / "lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        yield


def tickets(queue: Path) -> list[int]:
    return sorted(int(path.name) for path in queue.iterdir() if path.name.isdecimal())


def ahead_of(queue: Path, number: int) -> list[str]:
    """The runs with a lower ticket, whose tickets are deleted where the run is dead."""
    ahead: list[str] = []
    with changing(queue):
        for earlier in tickets(queue):
            if earlier >= number:
                break
            path = queue / str(earlier)
            with path.open(encoding="utf-8") as ticket:
                try:
                    fcntl.flock(ticket, fcntl.LOCK_SH | fcntl.LOCK_NB)
                except BlockingIOError:
                    ahead.append(ticket.read())
                else:
                    path.unlink()
    return ahead


@dataclass
class Turn:
    """The turn of a run, which ends with the block that holds it unless it is kept."""

    ticket: TextIO
    kept: bool = False

    def keep(self):
        """Hold the turn until the process ends, whatever program that runs by then."""
        # the lock lasts for as long as one copy of the descriptor is open
        os.set_inheritable(os.dup(self.ticket.fileno()), True)
        self.kept = True


@contextmanager
def turn(
    queue: Path, root: Path, worth_waiting: Callable[[], bool]
) -> Generator[Turn | None]:
    """Wait for the runs that joined the queue earlier, then hold the turn.

    a run that is no longer worth waiting for goes on without a turn, and is given none"""
    queue.mkdir(parents=True, exist_ok=True)
    started = time.monotonic()
    with changing(queue):
        number = max(tickets(queue), default=0) + 1
        path = queue / str(number)
        ticket = path.open("w", encoding="utf-8")
        fcntl.flock(ticket, fcntl.LOCK_EX | fcntl.LOCK_NB)
        _ = ticket.write(f"{root}, process {os.getpid()}")
        ticket.flush()
    held = Turn(ticket)
    with ticket:
        try:
            said: list[str] = []
            while ahead := ahead_of(queue, number):
                if ahead != said:
                    report("waiting", "heavy checks", f"{len(ahead)} ahead", ahead)
                    said = ahead
                time.sleep(LOOK_AGAIN)
                if not worth_waiting():
                    yield None
                    return
            if said:
                report("started", "heavy checks", f"waited {since(started)}", [])
            yield held
        finally:
            if not held.kept:
                with changing(queue):
                    path.unlink(missing_ok=True)


# ── on top of main ──────────────────────────────────────────────────────────────────


def lacking(root: Path) -> int:
    """How many commits of `main` the checkout lacks. with any, `main` cannot be
    fast-forwarded to it."""
    if not git(root, "for-each-ref", MAIN):
        return 0
    return int(git(root, "rev-list", "--count", f"HEAD..{MAIN}"))


def commits(count: int, kind: str = "commit") -> str:
    return f"{count} {kind}" + ("" if count == 1 else "s")


def branch_to_rebase(root: Path) -> str:
    """The branch that is checked out, refusing a checkout that no rebase would keep whole."""
    for state in ("rebase-merge", "rebase-apply"):
        if (root / git(root, "rev-parse", "--git-path", state)).exists():
            raise Refused("a rebase is in progress in the checkout: finish or abort it")
    branch = git(root, "branch", "--show-current")
    as_it_is = "`--no-rebase` checks it as it is"
    if not branch:
        raise Refused(f"the checkout is not on a branch to rebase. {as_it_is}")
    if git(root, "for-each-ref", MAIN):
        # a rebase replays what was merged commit by commit, and drops how it was resolved
        merges = int(git(root, "rev-list", "--count", "--merges", f"{MAIN}..HEAD"))
        if merges:
            merged = commits(merges, "merge commit")
            raise Refused(f"`{branch}` has {merged}, so is not rebased. {as_it_is}")
    return branch


def overwritten(root: Path) -> list[str]:
    """The ignored files here that a rebase would replace or delete, which git does unasked."""

    def paths(*arguments: str) -> set[str]:
        return {path.strip("\n") for path in git(root, *arguments).split("\0")} - {""}

    # on a disk that takes two names that differ in case for one
    ignores_case = (
        git(root, "config", "--default", "false", "core.ignorecase") == "true"
    )

    def same(path: str) -> str:
        return path.casefold() if ignores_case else path

    names = ("--name-only", "--no-renames", "-z")
    written = paths("diff", *names, "--diff-filter=A", "HEAD", MAIN)
    # each commit is written in turn, also where a later one takes a file away again
    written |= paths("log", *names, "--format=", f"{MAIN}..HEAD")
    written = {same(path) for path in written}
    others = ("ls-files", "--others", "--ignored", "--exclude-standard", "-z")

    def above(path: str) -> set[str]:
        return {str(parent) for parent in PurePosixPath(path).parents}

    # a directory takes the place of a file too, and a file that of a directory
    directories = {parent for path in written for parent in above(path)}
    return sorted(
        path
        for path in paths(*others)
        if same(path) in written | directories or above(same(path)) & written
    )


def rebase(root: Path):
    """Put the branch on top of `main`, or leave it as it was."""
    branch, before = branch_to_rebase(root), git(root, "rev-parse", "HEAD")
    lacked = commits(lacking(root))
    if lost := overwritten(root):
        why = "a rebase would overwrite or delete files that are here and ignored:"
        raise Refused("\n  ".join([why, *lost]))

    def start(*arguments: str) -> subprocess.Popen[str]:
        return subprocess.Popen(
            ["git", "-c", "advice.mergeConflict=false", "rebase", *arguments],
            cwd=root,
            stdin=subprocess.DEVNULL,
            stdout=out,
            stderr=subprocess.STDOUT,
            text=True,
            # where ctrl-c in the terminal does not reach it
            start_new_session=True,
        )

    def finish(process: subprocess.Popen[str]):
        """Give git the time to finish, as one that is ended leaves files behind."""
        with suppress(subprocess.TimeoutExpired):
            _ = process.wait(GRACE)
        if process.returncode is None:
            end(process)

    def undo() -> str:
        """Go back to where the branch was, and say whether that worked."""
        finish(start("--abort"))
        now = git(root, "branch", "--show-current"), git(root, "rev-parse", "HEAD")
        if now != (branch, before):
            return f"undoing that failed, and `{branch}` was at {before}"
        if left := git(root, "status", "--porcelain"):
            return f"`{branch}` is where it was, and git left this behind:\n{left}"
        return f"`{branch}` is as it was"

    with tempfile.TemporaryFile("w+", errors="replace") as out:
        process: subprocess.Popen[str] | None = None
        try:
            # a signal between the start of git and the assignment would lose track of it
            with signals_held():
                process = start("--quiet", "--no-update-refs", MAIN)
            code = process.wait()
        except BaseException:
            if process is not None:
                with signals_held():
                    finish(process)
                    if process.returncode != 0:
                        print(f"the rebase was ended: {undo()}", flush=True)
            raise
        if code != 0:
            with signals_held():
                undone = undo()
            _ = out.seek(0)
            said = out.read().strip()
            raise Refused(
                f"`{branch}` cannot be rebased onto `main`:\n{said}\n{undone}"
            )
    short = [git(root, "rev-parse", "--short", at) for at in (before, "HEAD")]
    moved = " is now ".join(short)
    report("rebased", branch, f"it lacked {lacked} of `main`", [moved])


def land(
    root: Path,
    state: Path,
    checks: Sequence[Check],
    *,
    rebases: bool = False,
    in_turn: bool = False,
) -> list[str]:
    """Run the checks, and return the names of those the tree has not passed.

    where it `rebases`, a branch that lacks commits of `main` is rebased once it has its turn,
    and `Rebased` raised: the checks of the new tree are for its own script to define. a run
    that is `in_turn` has the turn already"""
    if rebases:
        # said now, rather than after hours in the queue
        _ = branch_to_rebase(root)
    tree = git(root, "rev-parse", TREE)
    if problems := disturbed(root, tree):
        raise Refused("\n  ".join(["the checkout is not clean:", *problems]))
    queue = state / "queue"
    state = state / tree
    state.mkdir(parents=True, exist_ok=True)
    waiting = [check.name for check in checks]

    light = [check for check in checks if not check.heavy]
    with ThreadPoolExecutor(max(len(light), 1)) as pool:
        running = {pool.submit(perform, root, tree, state, c): c.name for c in light}
        for done in as_completed(running):
            if done.result():
                waiting.remove(running[done])
    heavy = [check for check in checks if check.heavy]

    def left() -> bool:
        return any(not record_of(state, check).is_file() for check in heavy)

    def behind() -> bool:
        return rebases and lacking(root) > 0

    def refuse_changes():
        # whatever ran next would be recorded against a tree it did not run on
        if disturbed(root, tree):
            raise Refused("the checkout changed, so the checks left were not run")

    def worth_waiting() -> bool:
        refuse_changes()
        # a run ahead can be of the same tree, and pass what this one waits to run
        return left() or behind()

    waits = not in_turn and (left() or behind())
    with turn(queue, root, worth_waiting) if waits else nullcontext() as held:
        if held is not None and behind():
            refuse_changes()
            rebase(root)
            held.keep()
            raise Rebased
        for check in heavy:
            refuse_changes()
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
    entries = tomllib.loads(path.read_text(encoding="utf-8")).get("failure", [])
    return {(entry["binary"], entry["test"]): entry["reason"] for entry in entries}


def why_not_installed(log: str) -> list[str]:
    """What kept the libraries of an mdtest from being installed, if anything did."""
    _, failed, after = log.partition(f"{NOT_INSTALLED}: ")
    if not failed:
        return []
    why = after.partition("\n")[0]
    # nextest has an `error:` of its own further down, for a failure that is not one of uv
    if why.startswith("`uv sync` failed"):
        error = re.search(r"^ *error: (.*)$", after, re.MULTILINE)
        why = error[1] if error else why
    return [f"its packages were not installed: {why}"]


def judge_tests(
    code: int,
    log: str,
    known: dict[Test, str],
    fails_alone: Callable[[Test], list[str] | None],
    *,
    whole_suite: bool,
) -> Verdict:
    """Sort the failures of a test run into the three groups.

    `fails_alone` runs one test, and gives what there is to say of its failure if it fails"""
    run = TestRun.read(code, log)
    if isinstance(run, str):
        return Verdict(False, [run])
    said = [f"{run.ran} tests, {len(run.failed)} failed"]
    if len(run.failed) > MOST_RUN_ALONE:
        return Verdict(False, [*said, "too many to run each of them alone"])

    real = False
    for test in run.failed:
        why = fails_alone(test)
        name = " ".join(test)
        if why is None:
            said.append(f"passes alone: {name}")
        elif test in known:
            said.append(f"known to fail here: {name}: {known[test]}")
        else:
            real = True
            said.append(f"FAILS ALONE: {name}")
        said += [f"  {line}" for line in why or []]
        if why is None and test in known:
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


def with_packages(version: str, group: str, scratch: Path) -> Path:
    """The python of a new environment holding a dependency group as it is locked."""
    environment = scratch / f"python-{version}-{group}"
    requirements = scratch / f"{group}.txt"
    # not resolved: the link is what makes python see the packages of the environment
    python = environment / "bin/python"
    export = ("uv", "export", "--quiet", "--locked", "--no-emit-project")
    for command in (
        [*export, "--only-group", group, "--output-file", str(requirements)],
        [
            *("uv", "venv", "--quiet", "--no-project"),
            *("--python", version, str(environment)),
        ],
        [
            *("uv", "pip", "install", "--quiet", "--python", str(python)),
            # the tests start python hundreds of times, often where it may not write bytecode, and
            # each start would compile all of `pytest` again
            "--compile-bytecode",
            *("--require-hashes", "--requirements", str(requirements)),
        ],
    ):
        ran = subprocess.run(command, cwd=ROOT, capture_output=True, text=True)
        if ran.returncode != 0:
            raise Refused(f"no python {version} with {group}:\n{ran.stderr.strip()}")
    return python


def tests(
    name: str,
    filterset: str,
    python: Path,
    state: Path,
    scratch: Path,
    *,
    provides: str,
    whole_suite: bool,
) -> Check:
    """The tests the filterset selects, on `python`. one that cannot import a
    module it needs fails when `provides` names the module, and is skipped otherwise."""
    temporary = scratch / name
    temporary.mkdir()
    environment = TEST_ENVIRONMENT | {
        "PYTHON": str(python),
        "BY_TEST_PYTHON_PROVIDES": provides,
        "TMPDIR": str(temporary),
        "CARGO_TERM_COLOR": "never",
    }

    def fails_alone(test: Test) -> list[str] | None:
        output = scratch / f"{name}.alone.log"
        with output.open("wb") as out:
            code = execute(ROOT, nextest(exactly(test)), environment, out)
        said = output.read_text(errors="replace")
        run = TestRun.read(code, said)
        if isinstance(run, TestRun) and run.passed == {test}:
            return None
        with (state / git(ROOT, "rev-parse", TREE) / f"{name}.alone.log").open(
            "a", encoding="utf-8"
        ) as log:
            _ = log.write(said)
        return why_not_installed(said)

    def judge(code: int, log: str) -> Verdict:
        known = known_failures(KNOWN_FAILURES)
        return judge_tests(code, log, known, fails_alone, whole_suite=whole_suite)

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
    crates = ("by_build", "by_ir", "by_irbuild", "by_opt", "by_codegen_c", "by_rt")
    native = " + ".join(
        [
            *(f"package(={crate})" for crate in crates),
            # the end-to-end tests that compile a module, which their names say
            "(binary_id(=ty::by_e2e) & test(/compil/))",
        ]
    )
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
        # the native backend supports python up to 3.14, so its tests run on that one
        tests(
            "suite-3.15",
            f"not (binary(=file_watching) + {native})",
            with_packages("3.15", "test-python", scratch),
            state,
            scratch,
            provides="pytest xdist coverage maturin",
            whole_suite=True,
        ),
        # beside the suite rather than in it: the divergence harness runs the mdtests that import
        # django wherever it can be imported, and those that declare models need settings
        tests(
            "django-3.15",
            "binary_id(=ty::by_e2e) & test(/^run_django_tests_/)",
            with_packages("3.15", "test-django", scratch),
            state,
            scratch,
            provides="django pytest",
            whole_suite=False,
        ),
        tests(
            "native-3.14",
            native,
            with_packages("3.14", "test-python", scratch),
            state,
            scratch,
            provides="pytest xdist coverage maturin",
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


def end_when_told():
    """Unwind when told to end, as ctrl-c does, so that the running check is ended too."""
    for told in ENDINGS:
        # python ends on ctrl-c by itself, and `nohup` has a run ignore the signal of its terminal closing
        if signal.getsignal(told) is signal.SIG_DFL:
            _ = signal.signal(told, lambda number, _: sys.exit(128 + number))


def main() -> int:
    leave_environment()
    end_when_told()
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
        allow_abbrev=False,
    )
    _ = parser.add_argument(
        "--clean", action="store_true", help="delete this checkout's build output"
    )
    _ = parser.add_argument(
        "--no-rebase",
        action="store_true",
        help="check the branch as it is, where `main` has moved too",
    )
    # for a run that has rebased its branch to give itself, and nobody else
    _ = parser.add_argument("--in-turn", action="store_true", help=argparse.SUPPRESS)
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
            failed = land(
                ROOT,
                state,
                checks(state, scratch),
                rebases=not args.no_rebase and not args.in_turn,
                in_turn=args.in_turn,
            )
    except Refused as why:
        print(f"refused: {why}", file=sys.stderr)
        return 2
    except Rebased:
        script = str(ROOT / "scripts/landing.py")
        os.execv(sys.executable, [sys.executable, script, "--in-turn"])
    commit = git(ROOT, "rev-parse", "--short", "HEAD")
    if failed:
        print(f"\n{commit} is not verified, over {', '.join(failed)}")
    else:
        print(
            f"\n{commit} passed every check: `mark-verified.sh` is justified once it is reviewed"
        )
    if lacks := lacking(ROOT):
        print(f"`main` cannot be fast-forwarded to it: it lacks {commits(lacks)}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
