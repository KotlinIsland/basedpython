# /// script
# requires-python = ">=3.10"
# dependencies = []
# ///

"""check the `basedpython` launcher of an installed `basedpython` wheel

`basedpython` is a small executable that runs the `by` beside it. no other test runs it: the
workspace builds `by` alone. this runs the installed one: its output and exit codes, its wildcards
on windows (expanded once, by `by`, and over more files than fit on a command line), and that
killing it ends `by` too

usage: python scripts/test_wheel_launcher.py <directory holding the installed `by` and `basedpython`>
"""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import threading
from pathlib import Path

WINDOWS = sys.platform == "win32"


def run(command: list[str] | str, cwd: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(command, cwd=cwd, capture_output=True, text=True, check=False)


def expect(result: subprocess.CompletedProcess[str], code: int, text: str) -> None:
    output = result.stdout + result.stderr
    if result.returncode != code or text not in output:
        sys.exit(
            f"`{result.args}` exited {result.returncode} (expected {code}), "
            f"wanting {text!r} in its output:\n{output}"
        )


def main() -> None:
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    scripts = sys.argv[1]
    suffix = ".exe" if WINDOWS else ""
    by = str(Path(scripts, f"by{suffix}"))
    launcher = str(Path(scripts, f"basedpython{suffix}"))

    with tempfile.TemporaryDirectory() as directory:
        project = Path(directory)
        # a `[tool.ruff]` table, so that no configuration above the directory is read
        (project / "pyproject.toml").write_text("[tool.ruff]\n")
        (project / "bad.py").write_text("import os\n")
        (project / "good.py").write_text("x = 1\n")

        expect(run([by, "--version"], project), 0, "by ")
        expect(run([launcher, "--version"], project), 0, "by ")
        expect(run([launcher, "lint", "--help"], project), 0, " lint [OPTIONS]")
        expect(
            run([launcher, "lint", "--no-cache", "good.py"], project),
            0,
            "All checks passed!",
        )
        expect(run([launcher, "lint", "--no-cache", "bad.py"], project), 1, "F401")
        expect(run([launcher, "--nope"], project), 2, "unexpected argument")
        stdin = subprocess.run(
            [launcher, "format", "-"],
            input="x=[1,2]\n",
            capture_output=True,
            text=True,
            check=False,
        )
        expect(stdin, 0, "x = [1, 2]")

        if WINDOWS:
            wildcards(launcher, project)

        killing_the_launcher_ends_by(launcher, project)


def wildcards(launcher: str, project: Path) -> None:
    # windows passes a command line unexpanded, so a string is the line `basedpython` gets
    launcher = subprocess.list2cmdline([launcher])
    expect(run(f"{launcher} lint --no-cache --select F401 b*.py", project), 1, "bad.py")
    expect(run(f'{launcher} lint --no-cache "b*.py"', project), 1, "b*.py")

    # expanded, these names are about 80,000 characters, more than the 32,767 of a windows
    # command line, so they reach `by` only if they are expanded after the launcher
    many = project / "many"
    many.mkdir()
    for i in range(2000):
        (many / f"module_with_a_long_name_{i:04}.py").write_text("x = 1\n")
    expect(run(f"{launcher} lint --no-cache *.py", many), 0, "All checks passed!")


def killing_the_launcher_ends_by(launcher: str, project: Path) -> None:
    server = subprocess.Popen(
        [launcher, "server"],
        cwd=project,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    )
    assert server.stdin is not None
    assert server.stdout is not None
    # an answer to `initialize` shows `by` is running before the launcher is killed
    request = json.dumps(
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"capabilities": {}},
        }
    ).encode()
    server.stdin.write(b"Content-Length: %d\r\n\r\n%s" % (len(request), request))
    server.stdin.flush()
    if not server.stdout.readline().startswith(b"Content-Length:"):
        sys.exit("`basedpython server` did not answer `initialize`")
    server.kill()
    server.wait()
    # `by` holds the other end of the server's stdout until it exits
    reader = threading.Thread(target=server.stdout.read, daemon=True)
    reader.start()
    reader.join(timeout=30)
    if reader.is_alive():
        sys.exit("`by` kept running after its `basedpython` launcher was killed")


if __name__ == "__main__":
    main()
