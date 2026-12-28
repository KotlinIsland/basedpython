"""check the examples in the basedpython docs against what `by` does with them

every `by` block is type-checked, and a block followed by the python it transpiles to is
transpiled too. what `by` says about each is recorded in `scripts/docs_examples.snap`: the
rule and the line of each diagnostic, the type each `reveal_type` shows, and each documented
line that is not in the real output. most examples are fragments, so the snapshot isn't
empty: it is there so that a change to it is seen

when this fails, a page or `by` has changed what an example does. correct the page if it is
wrong, and run this with `--write` to record what is left
"""

# /// script
# requires-python = ">=3.13"
# dependencies = []
# ///

from __future__ import annotations

import argparse
import difflib
import os
import re
import shutil
import subprocess
import sys
import sysconfig
import tempfile
import venv
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field
from itertools import zip_longest
from pathlib import Path

ROOT = Path(__file__).parent.parent
DOCS = ROOT / "docs/basedpython"
SNAPSHOT = ROOT / "scripts/docs_examples.snap"
EXTENSIONS = ROOT / "python/basedpython-extensions/src/basedpython_extensions"

PYPROJECT = """\
[project]
name = "docs-examples"
version = "0"
requires-python = ">=3.13"

[tool.ty.environment]
python-version = "3.13"
python-platform = "linux"

[tool.ty.experimental]
build-stamps = true
module-api = true
"""

FENCE = re.compile(r"^(\s*)(`{3,})\s*(\w*)")
DIAGNOSTIC = re.compile(r"(\S+?):(\d+):\d+: (\w+)\[([\w-]+)\] (.*)")

# prose between a block and the python after it that says the one becomes the other
LOWERS_TO = re.compile(r"transpile|becomes|output")

# an example leaves out what it isn't about, such as the import of a name it uses
ELIDED = {
    "unresolved-reference",
    "unresolved-import",
    "import-not-found",
    "empty-body",
    "undefined-reveal",
}


@dataclass
class Block:
    language: str
    start: int
    end: int
    lines: list[str]


@dataclass
class Example:
    page: str
    number: int
    lines: list[str]
    lowered: list[str] | None
    findings: list[str] = field(default_factory=list)

    @property
    def file(self) -> str:
        return re.sub(r"\W", "_", self.page.removesuffix(".md")) + f"_{self.number}.by"


def blocks(lines: list[str]) -> list[Block]:
    """the fenced code blocks of a page"""
    found: list[Block] = []
    fence = ""
    indent = 0
    for number, line in enumerate(lines):
        if fence:
            if line.strip() == fence:
                found[-1].end = number
                fence = ""
            else:
                found[-1].lines.append(line[indent:])
        elif match := FENCE.match(line):
            indent = len(match[1])
            fence = match[2]
            found.append(Block(match[3], number, number, []))
    return found


def examples() -> list[Example]:
    found: list[Example] = []
    for path in sorted(DOCS.rglob("*.md")):
        lines = path.read_text(encoding="utf-8").splitlines()
        page = path.relative_to(DOCS).as_posix()
        in_page = blocks(lines)
        number = 0
        for block, after in zip_longest(in_page, in_page[1:]):
            if block.language != "by":
                continue
            number += 1
            lowered = None
            if after is not None and after.language == "python":
                between = " ".join(lines[block.end + 1 : after.start])
                if len(between) < 400 and LOWERS_TO.search(between):
                    lowered = after.lines
            found.append(Example(page, number, block.lines, lowered))
    return found


def significant(lines: list[str]) -> list[str]:
    """`lines` without the comments, blank lines and spacing a page may write differently"""
    without_comments = (re.sub(r"(^|\s+)#.*$", "", line) for line in lines)
    return [" ".join(line.split()) for line in without_comments if line.strip()]


def run(by: Path, directory: Path, *arguments: str) -> subprocess.CompletedProcess[str]:
    environment = {
        name: value
        for name, value in os.environ.items()
        if name not in {"VIRTUAL_ENV", "CONDA_PREFIX", "PYTHONPATH"}
    }
    return subprocess.run(
        [by, *arguments],
        cwd=directory,
        env=environment,
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=False,
    )


def check(by: Path, directory: Path, found: list[Example]) -> None:
    result = run(
        by,
        directory,
        "check",
        "--no-server",
        "--output-format",
        "concise",
        "--exit-zero",
    )
    if result.returncode:
        sys.exit(f"`by check` failed:\n{result.stderr}")
    by_file = {example.file: example for example in found}
    for line in result.stdout.splitlines():
        match = DIAGNOSTIC.match(line)
        if match is None or match[4] in ELIDED or match[1] not in by_file:
            continue
        example = by_file[match[1]]
        said = f"{match[3]}[{match[4]}]"
        if match[4] == "revealed-type":
            said = match[5]
        source = example.lines[int(match[2]) - 1].strip()
        example.findings.append(f"{int(match[2]):>3} {said}: {source}")
    for example in found:
        example.findings.sort()


def transpile(by: Path, directory: Path, example: Example) -> None:
    if example.lowered is None:
        return
    result = run(by, directory, "transpile", example.file)
    if result.returncode:
        example.findings.append("    does not transpile")
        return
    output = set(significant(result.stdout.splitlines()))
    example.findings.extend(
        f"    not in the output: {line}"
        for line in significant(example.lowered)
        if line != "..." and line not in output
    )


def snapshot(by: Path) -> str:
    found = examples()
    with tempfile.TemporaryDirectory() as name:
        directory = Path(name).resolve()
        (directory / "pyproject.toml").write_text(PYPROJECT, encoding="utf-8")
        # with nothing installed but `basedpython_extensions`, which the examples import, what is
        # imported doesn't depend on the machine
        #
        # linked, as `python -m venv` does: macos scans a copied interpreter when it first runs,
        # which can take longer than `by` gives a `type def` to finish
        environment = directory / ".venv"
        venv.create(environment, symlinks=os.name != "nt")
        packages = sysconfig.get_path(
            "purelib", "venv", {"base": str(environment), "platbase": str(environment)}
        )
        extensions = shutil.copytree(EXTENSIONS, Path(packages) / EXTENSIONS.name)
        # its wheel has the marker that makes the checker read the `.by` source
        (extensions / "by.typed").touch()
        # and the python the source transpiles to, which the body of a `type def` runs
        source = str(EXTENSIONS / "__init__.by")
        module = run(by, directory, "transpile", "--min-version", "3.13", source)
        if module.returncode:
            sys.exit(f"`{EXTENSIONS.name}` does not transpile:\n{module.stderr}")
        (extensions / "__init__.py").write_text(module.stdout, encoding="utf-8")
        for example in found:
            text = "\n".join(example.lines) + "\n"
            (directory / example.file).write_text(text, encoding="utf-8")
        check(by, directory, found)
        with ThreadPoolExecutor(min(8, os.cpu_count() or 1)) as pool:
            list(pool.map(lambda example: transpile(by, directory, example), found))
    return "".join(
        f"{example.page} example {example.number}\n"
        + "".join(f"{finding}\n" for finding in example.findings)
        + "\n"
        for example in found
        if example.findings
    )


def main() -> int:
    parser = argparse.ArgumentParser(description="check the examples in the docs")
    parser.add_argument("by", type=Path, help="the `by` to check them with")
    parser.add_argument("--write", action="store_true", help="update the snapshot")
    arguments = parser.parse_args()

    actual = snapshot(arguments.by.resolve())
    if arguments.write:
        SNAPSHOT.write_text(actual, encoding="utf-8")
        return 0
    expected = SNAPSHOT.read_text(encoding="utf-8")
    if actual == expected:
        print("the examples do what the snapshot says")
        return 0
    sys.stdout.writelines(
        difflib.unified_diff(
            expected.splitlines(keepends=True),
            actual.splitlines(keepends=True),
            "recorded",
            "what `by` does",
        )
    )
    print(
        f"\nan example does something else than before. correct the page, or run "
        f"`{Path(__file__).name} --write`",
        file=sys.stderr,
    )
    return 1


if __name__ == "__main__":
    sys.exit(main())
