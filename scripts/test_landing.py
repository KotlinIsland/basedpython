"""tests for how `landing.py` skips, sorts and refuses, over commands that stand in for the checks

run with::

    uv run --no-project --with pytest pytest scripts/test_landing.py
"""

# /// script
# requires-python = ">=3.12"
# dependencies = ["pytest"]
#
# # the module under test is the sibling script, imported the way pytest imports it
# [tool.ty.environment]
# extra-paths = ["."]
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

import os
import re
import signal
import subprocess
import sys
import time
from collections.abc import Callable, Iterator
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import pytest
from landing import (
    BUILD_OUTPUT,
    CI,
    KNOWN_FAILURES,
    NOT_INSTALLED,
    TEST_ENVIRONMENT,
    Check,
    Refused,
    Test,
    Verdict,
    clean,
    exactly,
    execute,
    from_ci,
    git,
    judge_tests,
    known_failures,
    land,
    rebase,
    why_not_installed,
    with_packages,
)


@pytest.fixture
def root(tmp_path: Path) -> Path:
    return checkout(tmp_path / "checkout")


def checkout(root: Path) -> Path:
    (root / "crates").mkdir(parents=True)
    _ = git(root, "init", "-q")
    commit(root, root.name)
    return root


def commit(root: Path, text: str):
    _ = (root / "crates/file").write_text(text)
    _ = git(root, "add", ".")
    identity = ("-c", "user.name=t", "-c", "user.email=t@example.com")
    _ = git(root, *identity, "commit", "-q", "--no-gpg-sign", "-m", text)


def python(name: str, code: str, *, heavy: bool = False) -> Check:
    return Check(name, [sys.executable, "-c", code], heavy)


def counting(name: str, runs: Path, *, code: int = 0, heavy: bool = False) -> Check:
    """A check that writes down each time it runs."""
    script = f"open({str(runs)!r}, 'a').write({name!r}); raise SystemExit({code})"
    return python(name, script, heavy=heavy)


def test_a_check_is_repeated_until_it_passes_and_again_on_another_tree(
    root: Path, tmp_path: Path
):
    runs, state = tmp_path / "runs", tmp_path / "state"
    good, bad = counting("g", runs), counting("b", runs, code=1, heavy=True)
    assert land(root, state, [good, bad]) == ["b"]
    assert land(root, state, [good, bad]) == ["b"]
    assert runs.read_text() == "gbb"
    commit(root, "two")
    assert land(root, state, [good, bad]) == ["b"]
    assert runs.read_text() == "gbbgb"


def test_a_check_that_is_killed_is_no_pass(root: Path, tmp_path: Path):
    check = python("killed", "import os; os.kill(os.getpid(), 9)", heavy=True)
    assert land(root, tmp_path, [check]) == ["killed"]


def test_the_log_of_a_failed_check_outlives_the_next_run(root: Path, tmp_path: Path):
    runs = tmp_path / "runs"
    said = (
        f"open({str(runs)!r}, 'a').write('x'); print(len(open({str(runs)!r}).read()))"
    )
    check = python("bad", f"{said}; raise SystemExit(1)")
    assert land(root, tmp_path / "state", [check]) == ["bad"]
    assert land(root, tmp_path / "state", [check]) == ["bad"]
    logs = tmp_path / "state" / git(root, "rev-parse", "HEAD^{tree}")
    assert (logs / "bad.previous.log").read_text() == "1\n"
    assert (logs / "bad.log").read_text() == "2\n"


def test_a_landing_that_is_killed_leaves_no_pass(root: Path, tmp_path: Path):
    # the check kills the process running it, as a reboot would
    script = f"""
import sys
sys.path.insert(0, {str(Path(__file__).parent)!r})
from pathlib import Path
from landing import Check, land
kill = [sys.executable, "-c", "import os; os.kill(os.getppid(), 9)"]
land(Path({str(root)!r}), Path({str(tmp_path / "state")!r}), [Check("slow", kill, True)])
"""
    assert subprocess.run([sys.executable, "-c", script]).returncode == -9
    runs = tmp_path / "runs"
    assert land(root, tmp_path / "state", [counting("slow", runs)]) == []
    assert runs.read_text() == "slow"


def test_what_a_pass_said_is_said_again_when_it_is_skipped(
    root: Path, tmp_path: Path, capsys: pytest.CaptureFixture[str]
):
    def judge(_code: int, _log: str) -> Verdict:
        return Verdict(True, ["passes alone: a test"])

    check = Check("suite", [sys.executable, "-c", ""], True, {}, judge)
    for outcome in ("ok", "skipped"):
        assert land(root, tmp_path, [check]) == []
        printed = capsys.readouterr().out
        assert printed.startswith(outcome)
        assert "passes alone: a test" in printed


@pytest.mark.parametrize("leftover", ["untracked", "crates/a.snap.new"])
def test_a_checkout_that_is_not_clean_is_refused(
    leftover: str, root: Path, tmp_path: Path
):
    runs = tmp_path / "runs"
    _ = (root / leftover).write_text("")
    with pytest.raises(Refused, match="not clean"):
        _ = land(root, tmp_path, [counting("a", runs)])
    assert not runs.exists()


def test_an_ignored_pending_snapshot_is_refused(root: Path, tmp_path: Path):
    _ = (root / ".gitignore").write_text("*.pending-snap\n")
    commit(root, "two")
    _ = (root / "crates/.a.rs.pending-snap").write_text("")
    with pytest.raises(Refused, match="pending snapshot"):
        _ = land(root, tmp_path, [])


def test_a_check_that_changes_the_checkout_fails_and_ends_the_run(
    root: Path, tmp_path: Path
):
    runs = tmp_path / "runs"
    writes = python("writes", "open('crates/file', 'w').write('x')", heavy=True)
    with pytest.raises(Refused, match="were not run"):
        _ = land(root, tmp_path / "state", [writes, counting("a", runs, heavy=True)])
    assert not runs.exists()
    assert not list((tmp_path / "state").rglob("*.json"))


def test_heavy_checks_never_overlap(root: Path, tmp_path: Path):
    lock = tmp_path / "lock"
    alone = (
        f"import os, time; os.mkdir({str(lock)!r}); time.sleep(0.2);"
        f"os.rmdir({str(lock)!r})"
    )
    heavy = [python(name, alone, heavy=True) for name in "abc"]
    assert land(root, tmp_path / "state", heavy) == []


# ── test runs ───────────────────────────────────────────────────────────────────────

FLAKY = ("ty::by_e2e", "a_busy_machine_loses_this")
REAL = ("by_ir", "tests::a_real one")
LISTED = ("ty::by_e2e", "fails_here")
KNOWN = {LISTED: "its reason"}


PATIENCE = 120
"""Seconds before a wait that a busy machine explains is a failure."""


def until(happened: Callable[[], bool], what: str):
    end = time.monotonic() + PATIENCE
    while not happened():
        assert time.monotonic() < end, f"never happened: {what}"
        time.sleep(0.01)


@dataclass(frozen=True)
class Beside:
    """A landing in a process of its own."""

    process: subprocess.Popen[bytes]
    log: Path

    def said(self) -> str:
        return self.log.read_text()

    def says(self, text: str):
        until(lambda: text in self.said(), f"{text!r} in {self.said()!r}")

    def ends(self) -> int:
        return self.process.wait(PATIENCE)


type Start = Callable[..., Beside]


@pytest.fixture
def start(tmp_path: Path) -> Iterator[Start]:
    """Start landings that share a state directory, and leave none of them running."""
    started: list[Beside] = []

    def start(root: Path, *heavy: str, light: str | None = None) -> Beside:
        script = f"""
import signal, sys
sys.path.insert(0, {str(Path(__file__).parent)!r})
from pathlib import Path
import landing
landing.LOOK_AGAIN = 0.05
# a shell has what it starts in the background ignore ctrl-c, and `nohup` the other
signal.signal(signal.SIGINT, signal.default_int_handler)
signal.signal(signal.SIGHUP, signal.SIG_DFL)
landing.end_when_told()
light, heavy = {light!r}, {heavy!r}
checks = [landing.Check(f"h{{n}}", [sys.executable, "-c", c], True) for n, c in enumerate(heavy)]
if light is not None:
    checks.append(landing.Check("l", [sys.executable, "-c", light]))
sys.exit(bool(landing.land(Path({str(root)!r}), Path({str(tmp_path / "state")!r}), checks)))
"""
        log = tmp_path / f"{len(started)}.log"
        with log.open("wb") as out:
            process = subprocess.Popen(
                [sys.executable, "-c", script], stdout=out, stderr=subprocess.STDOUT
            )
        started.append(Beside(process, log))
        return started[-1]

    yield start
    for landing in started:
        landing.process.kill()
        _ = landing.process.wait()


@pytest.fixture
def held(tmp_path: Path) -> Iterator[Path]:
    """The file that releases the checks made by `holding`, which this does at the end."""
    release = tmp_path / "release"
    yield release
    release.touch()


def holding(started: Path, release: Path) -> str:
    """The code of a check that writes its process id, and runs until it is released."""
    return f"""
import os, time
from pathlib import Path
Path({str(started)!r}).write_text(str(os.getpid()))
end = time.monotonic() + {PATIENCE}
while not Path({str(release)!r}).exists() and time.monotonic() < end: time.sleep(0.01)
"""


def writing(runs: Path, text: str) -> str:
    return f"open({str(runs)!r}, 'a').write({text!r})"


def test_landings_take_turns_in_the_order_they_came(
    tmp_path: Path, start: Start, held: Path
):
    runs = tmp_path / "runs"
    a, b, c = (
        checkout(tmp_path / "a"),
        checkout(tmp_path / "b"),
        checkout(tmp_path / "c"),
    )
    first = start(a, holding(tmp_path / "started", held), writing(runs, "a"))
    until((tmp_path / "started").exists, "the first check started")
    second = start(b, writing(runs, "b"), writing(runs, "b"))
    second.says(f"(1 ahead)\n          {a}, process {first.process.pid}")
    third = start(c, writing(runs, "c"), light=writing(tmp_path / "light", "c"))
    third.says("(2 ahead)")
    # the light check of a run that waits has run, and nothing heavy has
    assert (tmp_path / "light").read_text() == "c"
    assert not runs.exists()
    held.touch()
    assert [first.ends(), second.ends(), third.ends()] == [0, 0, 0]
    # each keeps its turn through all its heavy checks
    assert runs.read_text() == "abbc"
    assert "waiting" not in first.said()
    assert [path.name for path in (tmp_path / "state/queue").iterdir()] == ["lock"]


def test_a_landing_that_is_killed_gives_up_its_turn(
    tmp_path: Path, start: Start, held: Path
):
    runs = tmp_path / "runs"
    a, b = checkout(tmp_path / "a"), checkout(tmp_path / "b")
    first = start(a, holding(tmp_path / "started", held))
    until((tmp_path / "started").exists, "the first check started")
    second = start(b, writing(runs, "b"))
    second.says("(1 ahead)")
    first.process.kill()
    assert second.ends() == 0
    assert runs.read_text() == "b"


@pytest.mark.parametrize("told", [signal.SIGTERM, signal.SIGHUP, signal.SIGINT])
def test_a_landing_that_is_told_to_end_ends_its_check(
    tmp_path: Path, start: Start, held: Path, told: signal.Signals
):
    started = tmp_path / "started"
    landing = start(checkout(tmp_path / "a"), holding(started, held))
    until(lambda: started.exists() and started.read_text() != "", "the check started")
    landing.process.send_signal(told)
    assert landing.ends() != 0
    with pytest.raises(ProcessLookupError):
        os.kill(int(started.read_text()), 0)
    assert [path.name for path in (tmp_path / "state/queue").iterdir()] == ["lock"]


def test_a_check_is_ended_by_a_signal_that_comes_as_it_starts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    made: list[subprocess.Popen[bytes]] = []

    class Interrupted(subprocess.Popen[bytes]):
        def __init__(self, *args: Any, **kwargs: Any):
            super().__init__(*args, **kwargs)
            made.append(self)
            signal.raise_signal(signal.SIGINT)

    monkeypatch.setattr(subprocess, "Popen", Interrupted)
    sleep = f"import time; time.sleep({PATIENCE})"
    before = signal.signal(signal.SIGINT, signal.default_int_handler)
    try:
        with (tmp_path / "log").open("wb") as out, pytest.raises(KeyboardInterrupt):
            _ = execute(tmp_path, [sys.executable, "-c", sleep], {}, out)
    finally:
        _ = signal.signal(signal.SIGINT, before)
        ended = [process.poll() for process in made]
        for process in made:
            process.kill()
    assert ended == [-signal.SIGTERM]


def test_a_landing_with_nothing_heavy_left_does_not_wait(
    tmp_path: Path, start: Start, held: Path
):
    runs = tmp_path / "runs"
    a, b = checkout(tmp_path / "a"), checkout(tmp_path / "b")
    assert start(b, writing(runs, "h")).ends() == 0
    first = start(a, holding(tmp_path / "started", held))
    until((tmp_path / "started").exists, "the first check started")
    assert start(b, writing(runs, "h"), light=writing(runs, "l")).ends() == 0
    assert runs.read_text() == "hl"
    assert first.process.poll() is None


def test_a_landing_stops_waiting_once_its_tree_has_passed(
    tmp_path: Path, start: Start, held: Path
):
    runs = tmp_path / "runs"
    a, b = checkout(tmp_path / "a"), checkout(tmp_path / "b")
    first = start(a, holding(tmp_path / "started", held))
    until((tmp_path / "started").exists, "the first check started")
    second = start(b, writing(runs, "b"))
    second.says("(1 ahead)")
    # another run of the same tree passed the check meanwhile
    _ = (
        tmp_path / "state" / git(b, "rev-parse", "HEAD^{tree}") / "h0.json"
    ).write_text('{"said": []}')
    assert second.ends() == 0
    assert "skipped h0" in second.said()
    assert not runs.exists()
    assert first.process.poll() is None


def test_a_checkout_that_changes_while_it_waits_is_refused(
    tmp_path: Path, start: Start, held: Path
):
    a, b = checkout(tmp_path / "a"), checkout(tmp_path / "b")
    first = start(a, holding(tmp_path / "started", held))
    until((tmp_path / "started").exists, "the first check started")
    second = start(b, "")
    second.says("(1 ahead)")
    _ = (b / "crates/file").write_text("changed")
    assert second.ends() != 0
    assert "the checkout changed" in second.said()
    assert first.process.poll() is None


# ── on top of main ──────────────────────────────────────────────────────────────────

SCRIPT = f"""
import os, signal, sys
sys.path.insert(0, {str(Path(__file__).parent)!r})
from pathlib import Path
import landing
landing.LOOK_AGAIN = 0.05
landing.GRACE = float(os.environ.get("GRACE", landing.GRACE))
landing.ROOT = Path(__file__).resolve().parent.parent
signal.signal(signal.SIGINT, signal.default_int_handler)
signal.signal(signal.SIGHUP, signal.SIG_DFL)
def check(name, heavy):
    wait = Path(os.environ["RUNS"], f"hold-{{landing.ROOT.name}}-{{name}}")
    code = f'''
import os, signal, time
from pathlib import Path
def wind_down(*_):
    time.sleep(0.5)
    Path({{str(wait)!r}} + ".ended").touch()
    os._exit(1)
signal.signal(signal.SIGTERM, wind_down)
with open(os.environ["RUNS"] + "/runs", "a") as runs:
    print({{landing.ROOT.name!r}}, {{name!r}}, *sorted(os.listdir("crates")), file=runs)
Path({{str(wait)!r}} + ".pid").write_text(str(os.getpid()))
end = time.monotonic() + {PATIENCE}
while Path({{str(wait)!r}}).exists() and time.monotonic() < end: time.sleep(0.01)
'''
    return landing.Check(name, [sys.executable, "-c", code], heavy)
landing.checks = lambda state, scratch: [check("light", False), check("heavy", True)]
sys.exit(landing.main())
"""


class Project:
    """A repository with a `main`, and runs of the script in worktrees of it.

    each check writes down the worktree it ran in and the files it found there"""

    def __init__(self, at: Path):
        self.at = at
        self.main = at / "main"
        self.runs = at / "runs"
        self.started: list[Beside] = []
        (self.main / "crates").mkdir(parents=True)
        (self.main / "scripts").mkdir()
        _ = git(self.main, "init", "-q", "-b", "main")
        for name, value in (
            ("user.name", "t"),
            ("user.email", "t@example.com"),
            ("commit.gpgsign", "false"),
        ):
            _ = git(self.main, "config", name, value)
        self.commit(self.main, "scripts/landing.py", SCRIPT)

    def worktree(self, name: str) -> Path:
        """A worktree on a branch of its own, which adds a file."""
        root = self.at / name
        _ = git(self.main, "worktree", "add", "-q", "-b", name, str(root), "main")
        self.commit(root, f"crates/{name}", name)
        return root

    def commit(self, root: Path, path: str, text: str):
        (root / path).parent.mkdir(exist_ok=True)
        _ = (root / path).write_text(text)
        _ = git(root, "add", ".")
        _ = git(root, "commit", "-q", "-m", path)

    def hold(self, name: str, check: str = "heavy") -> Path:
        """Have a check run until the file this returns is deleted."""
        path = self.at / f"hold-{name}-{check}"
        path.touch()
        return path

    def start(self, root: Path, *arguments: str) -> Beside:
        log = self.at / f"{len(self.started)}.log"
        with log.open("wb") as out:
            process = subprocess.Popen(
                [sys.executable, str(root / "scripts/landing.py"), *arguments],
                env=os.environ | {"RUNS": str(self.at)},
                stdout=out,
                stderr=subprocess.STDOUT,
                # so that a test can send to all of its process group, as a terminal does
                start_new_session=True,
            )
        self.started.append(Beside(process, log))
        return self.started[-1]

    def waiting(self, root: Path) -> tuple[Beside, Path]:
        """A run in `root` that waits for its turn, and the file whose deletion ends the run ahead."""
        hold = self.hold("ahead")
        _ = self.start(self.worktree("ahead"))
        self.ran("ahead heavy")
        run = self.start(root)
        run.says("(1 ahead)")
        return run, hold

    def ran(self, line: str):
        """Wait for a check whose line starts like this."""
        until(
            lambda: self.runs.exists() and f"\n{line}" in "\n" + self.runs.read_text(),
            f"{line!r} ran",
        )

    def ran_in(self, name: str) -> list[str]:
        """What each check that ran in a worktree found there."""
        lines = self.runs.read_text().splitlines() if self.runs.exists() else []
        return [
            line.removeprefix(f"{name} ")
            for line in lines
            if line.startswith(f"{name} ")
        ]

    def queue(self) -> list[str]:
        return [path.name for path in (self.main / ".git/by-landing/queue").iterdir()]


@pytest.fixture
def project(tmp_path: Path) -> Iterator[Project]:
    project = Project(tmp_path)
    yield project
    for run in project.started:
        run.process.terminate()
    for run in project.started:
        try:
            _ = run.process.wait(10)
        except subprocess.TimeoutExpired:
            run.process.kill()
            _ = run.process.wait()


def standing(root: Path) -> tuple[str, str, str]:
    """The branch, the commit and the changes of a checkout."""
    return (
        git(root, "symbolic-ref", "HEAD"),
        git(root, "rev-parse", "HEAD"),
        git(root, "status", "--porcelain"),
    )


def test_a_branch_is_checked_on_top_of_the_main_of_its_turn(project: Project):
    b = project.worktree("b")
    before = git(b, "rev-parse", "HEAD^{tree}")
    run, hold = project.waiting(b)
    # a run that joined later stays behind through all of the turn
    later = project.start(project.worktree("later"))
    later.says("(2 ahead)")
    _ = git(project.main, "update-ref", "refs/heads/main", "ahead")
    main = git(b, "rev-parse", "main")
    hold.unlink()
    assert run.ends() == 0
    assert later.ends() == 0
    assert project.ran_in("b") == ["light b", "light ahead b", "heavy ahead b"]
    turns = [line for line in project.runs.read_text().splitlines() if "heavy" in line]
    assert turns == ["ahead heavy ahead", "b heavy ahead b", "later heavy ahead later"]
    assert "rebased b" in run.said()
    assert git(b, "symbolic-ref", "--short", "HEAD") == "b"
    assert git(b, "rev-parse", "HEAD~") == main
    # nothing lands by itself
    assert git(b, "rev-parse", "main") == main
    # the pass is one of the tree it ran on
    state = project.main / ".git/by-landing"
    after = git(b, "rev-parse", "HEAD^{tree}")
    assert (state / after / "heavy.json").is_file()
    assert not (state / before / "heavy.json").exists()


def test_a_branch_is_left_alone_where_main_did_not_move(project: Project):
    b = project.worktree("b")
    before = standing(b)
    run, hold = project.waiting(b)
    hold.unlink()
    assert run.ends() == 0
    assert standing(b) == before
    assert project.ran_in("b") == ["light b", "heavy b"]
    assert "rebased" not in run.said()
    assert "cannot be fast-forwarded" not in run.said()


def test_a_rebase_that_conflicts_leaves_the_branch_as_it_was(project: Project):
    b = project.worktree("b")
    project.commit(b, "crates/both", "b")
    before = standing(b)
    run, hold = project.waiting(b)
    project.commit(project.main, "crates/both", "main")
    hold.unlink()
    assert run.ends() == 2
    assert "refused: `b` cannot be rebased onto `main`" in run.said()
    assert "crates/both" in run.said()
    assert standing(b) == before
    assert project.ran_in("b") == ["light b both"]
    assert project.queue() == ["lock"]


def test_changes_made_while_waiting_outlive_a_move_of_main(project: Project):
    b = project.worktree("b")
    run, hold = project.waiting(b)
    _ = (b / "crates/b").write_text("changed")
    before = standing(b)
    _ = git(project.main, "update-ref", "refs/heads/main", "ahead")
    hold.unlink()
    assert run.ends() == 2
    assert "the checkout changed" in run.said()
    assert standing(b) == before
    assert (b / "crates/b").read_text() == "changed"


def test_a_checkout_that_cannot_be_rebased_is_refused_before_it_waits(project: Project):
    detached = project.worktree("detached")
    _ = git(detached, "checkout", "-q", "--detach")
    merged = project.worktree("merged")
    _ = git(merged, "merge", "-q", "--no-ff", "-m", "merge", "detached")
    for root, why in ((detached, "not on a branch"), (merged, "1 merge commit")):
        before = git(root, "rev-parse", "HEAD")
        run = project.start(root)
        assert run.ends() == 2
        assert why in run.said()
        assert "--no-rebase" in run.said()
        assert project.ran_in(root.name) == []
        # it can be checked as it is
        assert project.start(root, "--no-rebase").ends() == 0
        assert git(root, "rev-parse", "HEAD") == before


def test_a_run_told_not_to_rebase_checks_the_branch_as_it_is(project: Project):
    b = project.worktree("b")
    before = standing(b)
    project.commit(project.main, "crates/main", "main")
    run = project.start(b, "--no-rebase")
    assert run.ends() == 0
    assert standing(b) == before
    assert project.ran_in("b") == ["light b", "heavy b"]
    assert "cannot be fast-forwarded" in run.said()


def test_a_move_of_main_during_the_turn_is_reported_and_the_next_run_rebases(
    project: Project,
):
    b = project.worktree("b")
    hold = project.hold("b")
    run = project.start(b)
    project.ran("b heavy b")
    project.commit(project.main, "crates/main", "main")
    hold.unlink()
    assert run.ends() == 0
    assert "`main` cannot be fast-forwarded to it: it lacks 1 commit" in run.said()
    # the tree has passed, and is still not the one that would land
    assert project.start(b).ends() == 0
    checked = ["light b", "heavy b", "light b main", "heavy b main"]
    assert project.ran_in("b") == checked
    again = project.start(b)
    assert again.ends() == 0
    assert "skipped heavy" in again.said()
    assert project.ran_in("b") == checked


def test_a_rebased_tree_has_to_pass_the_checks_of_its_own_script(project: Project):
    b = project.worktree("b")
    run, hold = project.waiting(b)
    more = 'check("heavy", True), check("new", True)]'
    script = SCRIPT.replace('check("heavy", True)]', more)
    assert script != SCRIPT
    project.commit(project.main, "scripts/landing.py", script)
    hold.unlink()
    assert run.ends() == 0
    assert project.ran_in("b") == ["light b", "light b", "heavy b", "new b"]


@pytest.mark.parametrize("told", [signal.SIGTERM, signal.SIGINT])
def test_a_check_after_a_rebase_is_ended_with_the_run(
    project: Project, told: signal.Signals
):
    b = project.worktree("b")
    _ = project.hold("b")
    project.commit(project.main, "crates/main", "main")
    run = project.start(b)
    project.ran("b heavy b main")
    pid = project.at / "hold-b-heavy.pid"
    until(lambda: pid.exists() and pid.read_text() != "", "the check started")
    run.process.send_signal(told)
    assert run.ends() != 0
    # it had the time to end by itself
    assert (project.at / "hold-b-heavy.ended").exists()
    with pytest.raises(ProcessLookupError):
        os.kill(int(pid.read_text()), 0)


def test_a_run_that_is_killed_after_a_rebase_gives_up_its_turn(project: Project):
    b = project.worktree("b")
    hold = project.hold("b")
    project.commit(project.main, "crates/main", "main")
    run = project.start(b)
    project.ran("b heavy b main")
    later = project.start(project.worktree("later"))
    later.says(f"(1 ahead)\n          {b}, process {run.process.pid}")
    os.killpg(run.process.pid, signal.SIGKILL)
    assert later.ends() == 0
    hold.unlink()
    # nothing of it runs on
    assert "passed every check" not in run.said()
    assert project.queue() == ["lock"]


def slow_rebase(project: Project) -> tuple[Path, Path]:
    """A worktree whose rebase goes on until the file this returns is deleted."""
    b = project.worktree("b")
    project.commit(b, "crates/both", "b")
    project.commit(project.main, "crates/both", "main")
    # git merges the file with this, in the middle of the rebase
    hold, rebasing = project.hold("b", "rebase"), project.at / "rebasing"
    merge = f"touch {rebasing}; while [ -e {hold} ]; do sleep 0.05; done; cp %B %A"
    _ = git(b, "config", "merge.slow.driver", merge)
    _ = (project.main / ".git/info/attributes").write_text("crates/both merge=slow\n")
    return b, hold


@pytest.mark.parametrize("told", [signal.SIGTERM, signal.SIGINT])
def test_a_run_told_to_end_during_a_rebase_finishes_it_first(
    project: Project, told: signal.Signals
):
    b, hold = slow_rebase(project)
    run = project.start(b)
    until((project.at / "rebasing").exists, "the rebase started")
    # to everything the run started, as a terminal does
    os.killpg(run.process.pid, told)
    # long enough for a git that was told as well to act on it
    time.sleep(0.5)
    hold.unlink()
    assert run.ends() not in (0, 2)
    branch, _, changes = standing(b)
    assert (branch, changes) == ("refs/heads/b", "")
    assert git(b, "log", "--format=%s", "main..") == "crates/both\ncrates/b"
    assert project.ran_in("b") == ["light b both"]
    assert project.queue() == ["lock"]


def test_a_rebase_that_hangs_is_undone_when_the_run_is_told_to_end(
    project: Project, monkeypatch: pytest.MonkeyPatch
):
    b, hold = slow_rebase(project)
    before = standing(b)
    monkeypatch.setenv("GRACE", "0.2")
    run = project.start(b)
    until((project.at / "rebasing").exists, "the rebase started")
    run.process.terminate()
    assert run.ends() not in (0, 2)
    hold.unlink()
    # git makes files for the merge that it leaves behind when it is ended
    assert (
        "`b` is where it was, and git left this behind:\n?? .merge_file" in run.said()
    )
    assert standing(b)[:2] == before[:2]
    assert project.queue() == ["lock"]


def test_a_run_whose_tree_has_passed_still_waits_to_be_rebased(project: Project):
    b = project.worktree("b")
    assert project.start(b).ends() == 0
    project.commit(project.main, "crates/main", "main")
    run, hold = project.waiting(b)
    # it looks several times whether it is still worth waiting
    time.sleep(0.5)
    assert run.process.poll() is None
    hold.unlink()
    assert run.ends() == 0
    assert "skipped light" in run.said()
    assert project.ran_in("b")[2:] == ["light b main", "heavy b main"]


def test_a_rebase_moves_one_branch_and_keeps_its_commits(project: Project):
    for name in ("rebase.updateRefs", "rebase.autoSquash", "rebase.autoStash"):
        _ = git(project.main, "config", name, "true")
    b = project.worktree("b")
    below = git(b, "rev-parse", "HEAD")
    _ = git(b, "branch", "below")
    _ = (b / "crates/b").write_text("fixed")
    _ = git(b, "commit", "-q", "-a", "--fixup", "HEAD")
    project.commit(project.main, "crates/main", "main")
    assert project.start(b).ends() == 0
    assert git(b, "rev-parse", "below") == below
    assert git(b, "log", "--format=%s", "main..") == "fixup! crates/b\ncrates/b"


@pytest.mark.parametrize(
    ("mine", "mains"),
    [
        ("notes", "notes"),
        ("notes", "notes/a"),
        ("notes/a", "notes"),
        ("notes", "NOTES"),
    ],
)
def test_an_ignored_file_is_not_overwritten_by_one_of_main(
    project: Project, mine: str, mains: str
):
    project.commit(project.main, ".gitignore", "notes\n")
    b = project.worktree("b")
    before = standing(b)
    ignores_case = git(b, "config", "--default", "false", "core.ignorecase") == "true"
    if mains == "NOTES" and not ignores_case:
        pytest.skip("the disk tells the two names apart")
    for root, path in ((b, mine), (project.main, mains)):
        (root / path).parent.mkdir(exist_ok=True)
        _ = (root / path).write_text(root.name)
    _ = git(project.main, "add", "--force", mains)
    _ = git(project.main, "commit", "-q", "-m", "notes")
    run = project.start(b)
    assert run.ends() == 2
    assert f"files that are here and ignored:\n  {mine}\n" in run.said()
    assert (b / mine).read_text() == "b"
    assert standing(b) == before


@pytest.mark.parametrize("tracked_by", ["main", "the branch alone"])
def test_an_ignored_file_the_branch_stopped_tracking_is_kept(
    project: Project, tracked_by: str
):
    if tracked_by == "main":
        project.commit(project.main, "notes", "main")
    b = project.worktree("b")
    if tracked_by != "main":
        project.commit(b, "notes", "b")
    _ = git(b, "rm", "-q", "--cached", "notes")
    project.commit(b, ".gitignore", "notes\n")
    _ = (b / "notes").write_text("mine")
    before = standing(b)
    project.commit(project.main, "crates/main", "main")
    run = project.start(b)
    assert run.ends() == 2
    assert (b / "notes").read_text() == "mine"
    assert standing(b) == before


def test_a_tracked_file_that_main_renames_is_no_ignored_one(project: Project):
    project.commit(project.main, "crates/Name", "name")
    project.commit(project.main, "crates/directory/file", "file")
    b = project.worktree("b")
    # the disk of a mac takes the first two for one name
    _ = git(project.main, "mv", "crates/Name", "crates/name")
    _ = git(project.main, "rm", "-q", "-r", "crates/directory")
    project.commit(project.main, "crates/directory", "a file now")
    run = project.start(b)
    assert run.ends() == 0
    assert project.ran_in("b")[1:] == [
        "light b directory name",
        "heavy b directory name",
    ]


def test_a_signal_as_a_rebase_starts_does_not_abandon_it(
    project: Project, monkeypatch: pytest.MonkeyPatch
):
    b = project.worktree("b")
    project.commit(project.main, "crates/main", "main")
    rebases: list[subprocess.Popen[Any]] = []

    class Interrupted(subprocess.Popen[Any]):
        def __init__(self, *args: Any, **kwargs: Any):
            super().__init__(*args, **kwargs)
            if "--no-update-refs" in args[0]:
                rebases.append(self)
                signal.raise_signal(signal.SIGINT)

    monkeypatch.setattr(subprocess, "Popen", Interrupted)
    before = signal.signal(signal.SIGINT, signal.default_int_handler)
    try:
        with pytest.raises(KeyboardInterrupt):
            rebase(b)
        # it was waited for, which is what sets this
        assert [process.returncode for process in rebases] == [0]
        assert git(b, "log", "--format=%s", "main..") == "crates/b"
        assert standing(b)[0] == "refs/heads/b"
    finally:
        _ = signal.signal(signal.SIGINT, before)


def test_a_rebase_somebody_else_left_unfinished_is_refused(project: Project):
    b = project.worktree("b")
    project.commit(b, "crates/both", "b")
    project.commit(project.main, "crates/both", "main")
    with pytest.raises(subprocess.CalledProcessError):
        _ = git(b, "rebase", "main")
    _ = git(b, "checkout", "-q", "-f", "b")
    before = standing(b)
    run = project.start(b)
    assert run.ends() == 2
    assert "a rebase is in progress" in run.said()
    assert standing(b) == before
    _ = git(b, "rebase", "--abort")


def nextest_log(*failed: Test, passed: tuple[Test, ...] = ()) -> str:
    """What nextest prints, with each failure named twice, as it does."""
    lines = ["    Finished `dev` profile"]
    results = [("PASS", t) for t in passed] + [("FAIL", t) for t in failed]
    total = len(results)
    lines += [
        f"        {status} [   0.300s] ({at:>5}/{total}) {binary} {name}"
        for at, (status, (binary, name)) in enumerate(results, 1)
    ]
    lines += [
        "────────────",
        f"     Summary [1628.025s] {total} tests run: {len(passed)} passed (2 slow), "
        f"{len(failed)} failed, 58 skipped",
    ]
    lines += [f"        SIGABRT [   0.300s] {binary} {name}" for binary, name in failed]
    return "\n".join([*lines, "error: test run failed", ""])


def judged(code: int, log: str, *alone: Test, whole_suite: bool = False) -> Verdict:
    def fails_alone(test: Test) -> list[str] | None:
        return None if test in alone else []

    return judge_tests(code, log, KNOWN, fails_alone, whole_suite=whole_suite)


def test_only_a_test_that_fails_alone_fails_the_run():
    verdict = judged(100, nextest_log(FLAKY, LISTED, passed=(REAL,)), FLAKY)
    assert verdict.passed
    assert "passes alone: ty::by_e2e a_busy_machine_loses_this" in verdict.said
    assert "known to fail here: ty::by_e2e fails_here: its reason" in verdict.said
    verdict = judged(100, nextest_log(FLAKY, LISTED, REAL), FLAKY)
    assert not verdict.passed
    assert "FAILS ALONE: by_ir tests::a_real one" in verdict.said


@pytest.mark.parametrize(
    ("log", "code", "alone", "said"),
    [
        (nextest_log(passed=(LISTED,)), 0, (), "take off"),
        (nextest_log(LISTED), 100, (LISTED,), "take it off"),
        (nextest_log(passed=(REAL,)), 0, (), "did not run"),
    ],
)
def test_a_known_failure_that_does_not_fail_is_reported(
    log: str, code: int, alone: tuple[Test, ...], said: str
):
    verdict = judged(code, log, *alone, whole_suite=True)
    assert verdict.passed
    assert said in "\n".join(verdict.said)


@pytest.mark.parametrize(
    ("log", "code"),
    [
        ("error: could not compile `ty`\n", 101),
        # even where the exit status says all is well
        ("", 0),
        (nextest_log(), 0),
        # nextest ran everything and broke afterwards
        (nextest_log(passed=(REAL,)), 1),
        # a failure the log does not name, which nothing can run again
        (nextest_log(REAL).replace(" by_ir ", " "), 100),
        (nextest_log(passed=(REAL,)).replace("1 tests", "1/9 tests"), 0),
        (nextest_log(*((f"b{n}", "t") for n in range(41))), 100),
    ],
)
def test_a_run_that_does_not_add_up_is_no_pass(log: str, code: int):
    everything = {("by_ir", "tests::a_real one")}
    assert not judged(code, log, *everything).passed


def test_a_test_whose_packages_could_not_be_installed_says_so():
    log = f"""
    test panicked: {NOT_INSTALLED}: `uv sync` failed with exit code Some(1):
    Using CPython 3.13.18
    error: Failed to download `attrs==26.1.0`
      cause: Network connectivity is disabled
"""
    why = why_not_installed(log)
    assert why == [
        "its packages were not installed: Failed to download `attrs==26.1.0`"
    ]
    verdict = judge_tests(
        100, nextest_log(REAL), KNOWN, lambda _: why, whole_suite=False
    )
    assert not verdict.passed
    assert verdict.said[1:] == ["FAILS ALONE: by_ir tests::a_real one", f"  {why[0]}"]
    outdated = f"test panicked: {NOT_INSTALLED}: Lockfile is out of date. Use one of"
    # nextest ends every run that fails with an error of its own
    outdated += "\nerror: test run failed\n"
    assert why_not_installed(outdated) == [
        "its packages were not installed: Lockfile is out of date. Use one of"
    ]
    assert why_not_installed("error: unexpected error: [invalid-assignment]") == []


def test_the_mdtests_of_real_libraries_are_not_skipped():
    # they pass without a word where the variable the harness reads is not set
    harness = (CI.parents[2] / "crates/ty_test/src/lib.rs").read_text(encoding="utf-8")
    named = re.findall(r'const MDTEST_EXTERNAL: &str = "(\w+)";', harness)
    assert [TEST_ENVIRONMENT.get(variable) for variable in named] == ["1"]
    assert f'expect("{NOT_INSTALLED}")' in harness


def test_a_test_is_named_exactly():
    assert exactly(("a::b", "f(x, y)")) == r"binary_id(=a::b) & test(=f(x\, y\))"


# ── the rest ────────────────────────────────────────────────────────────────────────


def test_clean_deletes_what_it_names_and_nothing_else(tmp_path: Path):
    target = tmp_path / "target"
    for name in (*BUILD_OUTPUT, "kept"):
        (target / name / "below").mkdir(parents=True)
    clean(tmp_path, target)
    assert [path.name for path in target.iterdir()] == ["kept"]


def test_clean_refuses_build_output_outside_the_checkout(tmp_path: Path):
    root, elsewhere = tmp_path / "root", tmp_path / "elsewhere"
    root.mkdir()
    (elsewhere / "debug").mkdir(parents=True)
    with pytest.raises(Refused):
        clean(root, elsewhere)
    (root / "target").symlink_to(elsewhere)
    with pytest.raises(Refused):
        clean(root, root / "target")
    (root / "target").unlink()
    (root / "target").mkdir()
    (root / "target/debug").symlink_to(elsewhere / "debug")
    with pytest.raises(Refused):
        clean(root, root / "target")
    assert (elsewhere / "debug").is_dir()


def test_what_the_repository_states_can_be_read():
    assert all(known_failures(KNOWN_FAILURES).values())
    for name in ("HAWK_VERSION", "RUSTUP_TOOLCHAIN"):
        assert f"{name}: " in CI.read_text(encoding="utf-8")
        assert from_ci(name)[0].isdigit()
    with pytest.raises(Refused):
        _ = from_ci("NO_SUCH_VERSION")


def test_a_python_whose_packages_are_not_locked_is_refused(tmp_path: Path):
    with pytest.raises(Refused, match="`no-such-group` is not defined"):
        _ = with_packages("3.15", "no-such-group", tmp_path)
