"""generate the tables of `docs/basedpython/features/polyfills.md` from what `by` does

each row has a sample, which is transpiled for every target version. the version a feature
was added in is the first one whose output keeps the sample as it is written, and the oldest
target is the first one that transpiles at all. the names that come from `typing_extensions`
are found by importing every name of the vendored `typing` stub
"""

# /// script
# requires-python = ">=3.11"
# dependencies = []
# ///

from __future__ import annotations

import argparse
import difflib
import re
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).parent.parent
PAGE = ROOT / "docs/basedpython/features/polyfills.md"
STDLIB = ROOT / "crates/ty_vendored/vendor/typeshed/stdlib"

VERSIONS = [f"3.{minor}" for minor in range(7, 16)]

# the feature, what it becomes, a sample of it, and what the output keeps when the target
# has it
POLYFILLED = [
    (
        "[`except A, B:`](#except-without-parentheses)",
        "`except (A, B):`",
        "try:\n    pass\nexcept OSError, ValueError:\n    pass\n",
        "except OSError, ValueError:",
    ),
    (
        "[type parameter defaults](#generic-classes-and-functions)",
        "`typing_extensions.TypeVar`",
        "class A[T = int]:\n    x: T\n",
        "class A[T = int]",
    ),
    (
        "[`class A[T]` and `def f[T]`](#generic-classes-and-functions)",
        "`TypeVar` and `Generic`",
        "class A[T]:\n    x: T\n",
        "class A[T]",
    ),
    (
        "[`type` statements](#type-aliases)",
        "`TypeAliasType`",
        "type A = int\n",
        "type A = int",
    ),
    (
        "[`match`](#match-statements)",
        "`if` and `elif`",
        "def f(x: object):\n    match x:\n        case 1:\n            print(x)\n",
        "match x:",
    ),
    (
        "[`X \\| Y` at runtime](#unions)",
        "`Union[X, Y]`",
        "A = int | str\n",
        "A = int | str",
    ),
]

NOT_POLYFILLED = [
    ("`except*`", "try:\n    pass\nexcept* OSError:\n    pass\n"),
    (
        "t-strings. a [custom string tag](string-tags.md) works on every version",
        'x = 1\ny = t"{x}"\n',
    ),
    (
        "quotes that are reused inside an f-string",
        'd = {"a": 1}\nx = f"{d["a"]}"\n',
    ),
    (
        "[reified type parameters](types-at-runtime.md#reified-type-parameters-of-a-function)",
        "def f[T]():\n    print(T)\n",
    ),
    (
        "reified type parameters with a default",
        "def f[T = int]():\n    print(T)\n",
    ),
    (
        "[destructuring](destructuring.md)",
        "def f(p: tuple[int, int]):\n    let (a, b) := p\n    print(a, b)\n",
    ),
    (
        "[`if let`](if-let.md)",
        "def f(x: object):\n    if let int(n) := x:\n        print(n)\n",
    ),
]

STANDARD_LIBRARY = [
    ("import datetime\n", "datetime.UTC"),
    ("import sys\n", "sys.exception()"),
    ("import math\nx = 1\n", "math.exp2(x)"),
]


class Transpiler:
    def __init__(self, by: Path, directory: Path):
        self.by = by
        self.directory = directory
        self.count = 0

    def __call__(self, sources: list[str]) -> list[dict[str, str]]:
        """the output of each of `sources` for each version that it transpiles for"""
        files: list[Path] = []
        for source in sources:
            path = self.directory / f"sample_{self.count}.by"
            self.count += 1
            path.write_text(source, encoding="utf-8")
            files.append(path)

        def one(job: tuple[Path, str]) -> str | None:
            path, version = job
            result = subprocess.run(
                [self.by, "transpile", path.name, "--min-version", version],
                cwd=self.directory,
                capture_output=True,
                text=True,
                encoding="utf-8",
                check=False,
            )
            return None if result.returncode else result.stdout

        with ThreadPoolExecutor(6) as pool:
            outputs = iter(
                list(pool.map(one, [(path, v) for path in files for v in VERSIONS]))
            )
        return [
            {v: output for v in VERSIONS if (output := next(outputs)) is not None}
            for _ in files
        ]


def table(header: list[str], rows: list[list[str]]) -> str:
    widths = [max(len(row[i]) for row in [header, *rows]) for i in range(len(header))]

    def line(cells: list[str]) -> str:
        padded = (cell.ljust(width) for cell, width in zip(cells, widths, strict=True))
        return "| " + " | ".join(padded) + " |\n"

    return line(header) + line(["-" * w for w in widths]) + "".join(map(line, rows))


def first(versions: dict[str, str], keeps: str) -> str:
    """the first version from which on every output has `keeps` in it"""
    added = None
    for version in reversed(VERSIONS):
        if keeps not in versions.get(version, ""):
            break
        added = version
    if added is None:
        sys.exit(f"no target version keeps `{keeps}`")
    return added


def public_names(module: str) -> list[str]:
    """every name a stub lists in its `__all__`, whichever version adds it"""
    stub = next(p for p in STDLIB.glob(f"{module}.*") if p.suffix in {".pyi", ".byi"})
    exported = re.findall(
        r"^\s*__all__ \+?= \[(.*?)\]",
        stub.read_text(encoding="utf-8"),
        re.DOTALL | re.MULTILINE,
    )
    return sorted(
        {name for names in exported for name in re.findall(r'"(\w+)"', names)}
    )


def redirected(outputs: dict[str, str], names: list[str]) -> dict[str, str]:
    """the names that come from `typing_extensions`, each with the version that adds it"""
    added: dict[str, str] = {}
    for version, output in outputs.items():
        # an import nothing evaluates is lazy, and is written as a call
        moved = " ".join(
            statement
            for line in output.splitlines()
            for statement in line.split("; ")
            if "typing_extensions" in statement
        )
        for name in names:
            if re.search(rf"\b{name}\b", moved):
                added[name] = VERSIONS[VERSIONS.index(version) + 1]
    return added


def tables(transpile: Transpiler) -> dict[str, str]:
    summary = [
        [feature, first(outputs, keeps), becomes, next(iter(outputs))]
        for (feature, becomes, _, keeps), outputs in zip(
            POLYFILLED, transpile([row[2] for row in POLYFILLED]), strict=True
        )
    ]
    missing = [
        [feature, next(iter(outputs))]
        for (feature, _), outputs in zip(
            NOT_POLYFILLED, transpile([row[1] for row in NOT_POLYFILLED]), strict=True
        )
    ]

    modules = {module: public_names(module) for module in ["typing", "warnings"]}
    by_version: dict[str, list[str]] = {}
    for (module, names), outputs in zip(
        modules.items(),
        transpile([f"from {m} import {', '.join(n)}\n" for m, n in modules.items()]),
        strict=True,
    ):
        for name, version in redirected(outputs, names).items():
            suffix = "" if module == "typing" else f" from `{module}`"
            by_version.setdefault(version, []).append(f"`{name}`{suffix}")

    library = []
    for (_, sample), outputs in zip(
        STANDARD_LIBRARY,
        transpile([f"{setup}print({sample})\n" for setup, sample in STANDARD_LIBRARY]),
        strict=True,
    ):
        printed = re.search(
            r"^print\((.*)\)$", next(iter(outputs.values())), re.MULTILINE
        )
        if printed is None:
            sys.exit(f"nothing is written for `{sample}`")
        library.append([f"`{sample}`", first(outputs, sample), f"`{printed[1]}`"])

    return {
        "summary": table(
            ["feature", "added in", "output for an older target", "oldest target"],
            summary,
        ),
        "not polyfilled": table(["feature", "oldest target"], missing),
        "typing names": table(
            ["added in", "names"],
            [
                [version, ", ".join(by_version[version])]
                for version in VERSIONS
                if version in by_version
            ],
        ),
        "standard library": table(["source", "added in", "output"], library),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="generate the tables of polyfills.md")
    parser.add_argument("by", type=Path, help="the `by` to generate them with")
    parser.add_argument("--write", action="store_true", help="update the page")
    arguments = parser.parse_args()

    with tempfile.TemporaryDirectory() as name:
        directory = Path(name).resolve()
        (directory / "pyproject.toml").write_text(
            '[project]\nname = "samples"\nversion = "0"\n', encoding="utf-8"
        )
        generated = tables(Transpiler(arguments.by.resolve(), directory))

    current = PAGE.read_text(encoding="utf-8")
    page = current
    for name, text in generated.items():
        begin, end = f"<!-- begin generated: {name} -->", "<!-- end generated -->"
        page, replaced = re.subn(
            rf"{re.escape(begin)}\n.*?{re.escape(end)}",
            lambda _, whole=f"{begin}\n\n{text}\n{end}": whole,
            page,
            flags=re.DOTALL,
        )
        if replaced != 1:
            sys.exit(f"{PAGE.name} has to have one `{begin}`")
    if page == current:
        print(f"{PAGE.name} is up to date")
        return 0
    if arguments.write:
        PAGE.write_text(page, encoding="utf-8")
        return 0
    sys.stdout.writelines(
        difflib.unified_diff(
            current.splitlines(keepends=True),
            page.splitlines(keepends=True),
            "polyfills.md",
            "generated",
        )
    )
    print(f"\nrun `{Path(__file__).name} --write`", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
