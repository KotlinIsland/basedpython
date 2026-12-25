"""tests for how `bg.sh` tells its own job from another process

run with::

    uv run --no-project --with pytest --with pytest-xdist pytest -n 4 scripts/test_bg.py
"""

# /// script
# requires-python = ">=3.12"
# dependencies = ["pytest"]
# ///

from __future__ import annotations

import os
import signal
import subprocess
import time
from collections.abc import Callable, Iterator
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parent / "bg.sh"

LEFT_ALONE = "is another process now, and was left alone"

type Bg = Callable[..., str]


@pytest.fixture
def markers(tmp_path: Path) -> Path:
    return tmp_path / "é markers"


@pytest.fixture
def bg(markers: Path) -> Iterator[Bg]:
    # in this locale `ps` does not write the name of the markers' directory as it is
    environment = {"BY_BG_DIR": str(markers), "LC_ALL": "C"}

    def run(*arguments: str | Path, before: str = "", **variables: str) -> str:
        result = subprocess.run(
            ["bash", "-c", f'{before}\nexec bash "$@"', "-", SCRIPT, *arguments],
            env=os.environ | environment | variables,
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=120,
        )
        return (result.stdout + result.stderr).strip()

    yield run
    for job in markers.glob("*.pid"):
        _ = run("stop", job.stem)


@pytest.fixture
def stranger() -> Iterator[subprocess.Popen[bytes]]:
    """a live process that leads a group of its own, as an app does"""
    with subprocess.Popen(["sleep", "120"], start_new_session=True) as process:
        yield process
        process.kill()


@pytest.fixture
def no_ps(tmp_path: Path) -> str:
    """a `PATH` whose `ps` fails, as it does in a sandbox"""
    (tmp_path / "bin").mkdir()
    (tmp_path / "bin/ps").symlink_to("/usr/bin/false")
    return f"{tmp_path / 'bin'}{os.pathsep}{os.environ['PATH']}"


def eventually(condition: Callable[[], bool]):
    deadline = time.monotonic() + 60
    while not condition():
        assert time.monotonic() < deadline
        time.sleep(0.05)


def shown_of(pid: int, column: str) -> str:
    result = subprocess.run(
        ["ps", "-o", f"{column}=", "-p", str(pid)], capture_output=True, text=True
    )
    return result.stdout.strip()


def is_alive(pid: int) -> bool:
    return shown_of(pid, "stat")[:1] not in {"", "Z"}


def pid_of(markers: Path, name: str) -> int:
    return int((markers / f"{name}.pid").read_text().split()[0])


def test_a_job_that_ends_says_how(bg: Bg):
    assert bg("status", "job") == "missing"
    assert bg("start", "job", "bash", "-c", "echo out; exit 3").startswith("started")
    assert bg("wait", "job", "60") == "done rc=3"
    assert bg("log", "job") == "out"
    assert bg("stop", "job") == "already done rc=3"


def test_a_job_is_running_from_its_start_until_it_is_stopped(
    bg: Bg, markers: Path, tmp_path: Path
):
    child = tmp_path / "child"
    _ = bg("start", "job", "bash", "-c", 'echo $$ > "$1"; sleep 120; :', "-", child)
    assert bg("status", "job") == "running"
    assert bg("wait", "job", "1") == "running (5s elapsed, call again)"
    assert bg("wait", "job", "0") == "running (0s elapsed, call again)"
    assert "already running" in bg("start", "job", "true")
    eventually(lambda: child.is_file() and child.read_text().strip() != "")
    assert bg("stop", "job") == "stopped job"
    assert not is_alive(pid_of(markers, "job"))
    assert not is_alive(int(child.read_text()))
    assert bg("status", "job") == "stopped (by request) rc=143"
    assert bg("stop", "job") == "already stopped (by request) rc=143"


def test_a_job_is_running_while_it_is_being_started(bg: Bg, markers: Path):
    markers.mkdir()
    _ = (markers / "job.log").write_text("")
    assert bg("status", "job") == "running"
    assert "still being started" in bg("stop", "job")


# the wrapper of a job is what `ps` is asked for, and neither of these may end it
@pytest.mark.parametrize("command", [["exec", "sleep"], ["eval", "exec sleep"]])
def test_a_command_that_replaces_its_shell_is_still_the_job(bg: Bg, command: list[str]):
    _ = bg("start", "job", *command, "120")
    assert bg("status", "job") == "running"
    assert bg("stop", "job") == "stopped job"
    _ = bg("start", "job", *command, "0")
    assert bg("wait", "job", "60") == "done rc=0"


def test_stop_waits_for_a_job_to_clean_up(bg: Bg, tmp_path: Path):
    ready, cleaned = tmp_path / "ready", tmp_path / "cleaned"
    script = """
        trap 'sleep 3; touch "$2"; exit 7' TERM
        touch "$1"
        for _ in {1..600}; do sleep .1; done
    """
    _ = bg("start", "job", "bash", "-c", script, "-", ready, cleaned)
    eventually(ready.exists)
    assert bg("stop", "job") == "stopped job"
    assert cleaned.exists()
    assert bg("status", "job") == "stopped (by request) rc=7"


@pytest.mark.parametrize("command", [["eval"], ["bash", "-c"]])
def test_stop_ends_a_command_that_ignores_the_first_signal(
    bg: Bg, tmp_path: Path, command: list[str]
):
    child = tmp_path / "child"
    script = f"trap '' TERM; sleep 120 & echo $! > '{child}'; wait"
    _ = bg("start", "job", *command, script)
    eventually(lambda: child.is_file() and child.read_text().strip() != "")
    assert bg("stop", "job") == "stopped job"
    assert not is_alive(int(child.read_text()))
    assert bg("status", "job") == "stopped (by request)"


def test_stop_reports_what_outlives_the_command(bg: Bg, tmp_path: Path):
    child = tmp_path / "child"
    script = """(trap '' TERM; exec sleep 30) & echo $! > "$1"; sleep 120; :"""
    _ = bg("start", "job", "bash", "-c", script, "-", child)
    eventually(lambda: child.is_file() and child.read_text().strip() != "")
    # it ignores the signal for certain once it has become `sleep`
    eventually(lambda: shown_of(int(child.read_text()), "command") == "sleep 30")
    assert bg("stop", "job") == "stopped job, but 1 process(es) remain in its group"
    assert is_alive(int(child.read_text()))


def test_a_job_that_is_being_stopped_does_not_read_as_finished(bg: Bg, tmp_path: Path):
    ready = tmp_path / "ready"
    # what outlives the command keeps `stop` waiting after the job itself has ended
    script = """
        (trap '' TERM; exec sleep 30) &
        trap 'exit 0' TERM
        touch "$1"
        for _ in {1..600}; do sleep .1; done
    """
    _ = bg("start", "job", "bash", "-c", script, "-", ready)
    eventually(ready.exists)
    with ThreadPoolExecutor() as pool:
        stop = pool.submit(bg, "stop", "job")
        answers: list[str] = []
        while not answers or answers[-1] == "running":
            answers.append(bg("status", "job"))
        assert answers[-1] == "stopped (by request) rc=0"

        assert bg("start", "job", "sleep", "120").startswith("started")
        assert not stop.done()
        assert stop.result().startswith("stopped job, but")
    assert bg("status", "job") == "running"
    assert bg("stop", "job") == "stopped job"


def test_a_command_that_a_signal_ended_leaves_its_exit_status(bg: Bg, markers: Path):
    _ = bg("start", "job", "sleep", "120")
    os.killpg(pid_of(markers, "job"), signal.SIGTERM)
    assert bg("wait", "job", "60") == f"done rc={128 + signal.SIGTERM}"


def test_a_job_does_not_read_as_stopped_for_another_of_its_name(bg: Bg, markers: Path):
    _ = bg("start", "job", "true")
    assert bg("wait", "job", "60") == "done rc=0"
    _ = (markers / "job.stopped").write_text("by-bg-1-2-3\n")
    assert bg("status", "job") == "done rc=0"


def test_status_answers_for_the_job_that_took_the_name_meanwhile(bg: Bg, markers: Path):
    _ = bg("start", "job", "sleep", "120")
    os.killpg(pid_of(markers, "job"), signal.SIGKILL)
    eventually(lambda: not is_alive(pid_of(markers, "job")))
    restart = f"""
        sleep() {{ (unset -f sleep; bash '{SCRIPT}' start job sleep 120 &>/dev/null); }}
        export -f sleep
    """
    assert bg("status", "job", before=restart) == "running"


def test_a_job_that_was_killed_has_died(bg: Bg, markers: Path):
    _ = bg("start", "job", "sleep", "120")
    os.killpg(pid_of(markers, "job"), signal.SIGKILL)
    eventually(lambda: not is_alive(pid_of(markers, "job")))
    assert bg("status", "job").startswith("died")
    assert bg("stop", "job") == "not running"


def test_another_process_with_the_pid_of_a_dead_job_is_left_alone(
    stranger: subprocess.Popen[bytes], bg: Bg, markers: Path
):
    markers.mkdir()
    _ = (markers / "job.log").write_text("")
    _ = (markers / "job.pid").write_text(f"{stranger.pid} by-bg-1-2-3\n")

    assert bg("status", "job").startswith("died")
    assert bg("wait", "job", "60").startswith("died")
    assert bg("stop", "job") == f"not running — pid {stranger.pid} {LEFT_ALONE}"
    assert stranger.poll() is None

    assert bg("start", "job", "true").startswith("started")
    assert bg("wait", "job", "60") == "done rc=0"
    assert stranger.poll() is None


def test_a_job_of_another_checkout_with_the_pid_of_a_dead_job_is_left_alone(
    bg: Bg, markers: Path, tmp_path: Path
):
    other = tmp_path / "other"
    _ = bg("start", "job", "sleep", "120", BY_BG_DIR=str(other))
    os.killpg(pid_of(other, "job"), signal.SIGKILL)
    _ = bg("start", "job", "sleep", "120")
    token = (other / "job.pid").read_text().split()[1]
    pid = pid_of(markers, "job")
    _ = (other / "job.pid").write_text(f"{pid} {token}\n")

    assert bg("status", "job", BY_BG_DIR=str(other)).startswith("died")
    left_alone = f"not running — pid {pid} {LEFT_ALONE}"
    assert bg("stop", "job", BY_BG_DIR=str(other)) == left_alone
    assert bg("status", "job") == "running"


# as `bg.sh` wrote the file before its jobs had tokens
def test_a_process_whose_pid_file_has_no_token_may_be_the_job(
    stranger: subprocess.Popen[bytes], bg: Bg, markers: Path
):
    markers.mkdir()
    _ = (markers / "job.log").write_text("")
    _ = (markers / "job.pid").write_text(f"{stranger.pid}\n")

    assert bg("status", "job").startswith("unknown")
    assert "cannot tell" in bg("stop", "job")
    advice = bg("start", "job", "true")
    assert "may still be running" in advice
    assert stranger.poll() is None

    for marker in (markers / "job.pid", markers / "job.log"):
        assert str(marker) in advice
        marker.unlink()
    assert bg("start", "job", "true").startswith("started")


def test_a_job_with_an_empty_pid_file_is_not_called_dead(bg: Bg, markers: Path):
    markers.mkdir()
    _ = (markers / "job.log").write_text("")
    _ = (markers / "job.pid").write_text("")
    assert bg("status", "job").startswith("unknown")


def test_a_job_is_not_called_dead_where_ps_does_not_work(
    bg: Bg, markers: Path, no_ps: str
):
    assert bg("start", "job", "sleep", "120", PATH=no_ps).startswith("started")
    assert bg("status", "job", PATH=no_ps).startswith("unknown")
    waited = bg("wait", "job", "1", PATH=no_ps)
    assert waited.startswith("unknown")
    assert waited.endswith("(5s elapsed, call again)")
    assert "cannot tell" in bg("stop", "job", PATH=no_ps)
    assert "may still be running" in bg("start", "job", "true", PATH=no_ps)
    assert bg("status", "job") == "running"

    _ = bg("start", "short", "true", PATH=no_ps)
    assert bg("wait", "short", "60", PATH=no_ps) == "done rc=0"


def test_a_job_is_not_called_dead_where_it_may_not_be_signalled(bg: Bg, markers: Path):
    refuse = "kill() { return 1; }; export -f kill"
    assert bg("start", "job", "sleep", "120", before=refuse).startswith("started")
    assert bg("status", "job", before=refuse) == "running"
    assert "may still be running" in bg("stop", "job", before=refuse)
    assert bg("status", "job") == "running"
    # that `stop` did not end it, so it is not what ended it later
    os.killpg(pid_of(markers, "job"), signal.SIGKILL)
    assert bg("status", "job").startswith("died")


@pytest.mark.parametrize(
    ("ignored", "status"),
    [("trap '' TERM", "running"), ("", "stopped (by request) rc=143")],
)
def test_stop_does_not_guess_where_ps_stops_working(
    bg: Bg, tmp_path: Path, ignored: str, status: str
):
    once = f"""ps() {{ mkdir '{tmp_path}/asked' 2>/dev/null && command ps "$@"; }}"""
    _ = bg("start", "job", "sleep", "120", before=ignored)
    stopped = bg("stop", "job", before=f"{once}; export -f ps")
    assert "may still be running" in stopped
    assert bg("status", "job") == status


def test_a_job_is_not_run_where_an_earlier_one_cannot_be_cleared(
    bg: Bg, markers: Path, tmp_path: Path
):
    assert bg("start", "job", "true").startswith("started")
    assert bg("wait", "job", "60") == "done rc=0"
    (markers / "job.stopped").mkdir()
    assert "started" not in bg("start", "job", "touch", tmp_path / "ran")
    assert not (tmp_path / "ran").exists()


def test_a_job_whose_pid_cannot_be_written_is_not_run(
    bg: Bg, markers: Path, tmp_path: Path
):
    (markers / "job.new").mkdir(parents=True)
    assert "job did not start" in bg("start", "job", "touch", tmp_path / "ran")
    assert not (tmp_path / "ran").exists()
    assert bg("status", "job") == "missing"
