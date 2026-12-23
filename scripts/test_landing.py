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

import subprocess
import sys
from pathlib import Path

import pytest
from landing import (
    BUILD_OUTPUT,
    CI,
    KNOWN_FAILURES,
    Check,
    Refused,
    Test,
    Verdict,
    clean,
    exactly,
    from_ci,
    git,
    judge_tests,
    known_failures,
    land,
)


@pytest.fixture
def root(tmp_path: Path) -> Path:
    root = tmp_path / "checkout"
    (root / "crates").mkdir(parents=True)
    _ = git(root, "init", "-q")
    commit(root, "one")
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
    return judge_tests(code, log, KNOWN, lambda t: t in alone, whole_suite=whole_suite)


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
