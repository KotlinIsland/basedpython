# /// script
# requires-python = ">=3.10"
# dependencies = []
# ///
"""List the module-level functions of the stdlib that are written in C.

reading such a function off a class doesn't bind it, where a function written in python
becomes a method, and a stub declares both with a `def`. so ask the interpreters: a name is
listed when every one of them that has it holds a `builtin_function_or_method` there.

    uv run scripts/generate_builtin_functions.py python3.10 python3.11 python3.12 ...

a function the interpreters asked don't have, as a windows one on another platform, keeps the
entry it has. the stubs are marked from the list by `by_typeshed_patch`
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
STDLIB = ROOT / "crates/ty_vendored/vendor/typeshed/stdlib"
TABLE = ROOT / "crates/by_typeshed_patch/src/patches/builtin_functions.txt"

# importing these does something: one opens a browser, the other prints
SKIPPED = {"antigravity", "this"}

# a stub module python only has as an attribute of another one
ATTRIBUTES = {"sys._monitoring": "sys.monitoring", "sys.__jit": "sys._jit"}

MODIFIER = "abstract|async|class|data|final|frozen|override|private|protected|static"
DEFINITION = re.compile(rf"^ *(?:(?:{MODIFIER}) )*(class|protocol|def) +([A-Za-z_]\w*)")

PROBE = """
import contextlib, importlib, io, json, sys, types, warnings

warnings.simplefilter("ignore")
answers = {}
missing = []
request = json.load(sys.stdin)
for module, names in request["declared"].items():
    try:
        if module in request["attributes"]:
            package, name = request["attributes"][module].split(".")
            namespace = vars(getattr(importlib.import_module(package), name))
        else:
            with contextlib.redirect_stdout(io.StringIO()):
                namespace = vars(importlib.import_module(module))
    except BaseException:
        missing.append(module)
        continue
    for name in names:
        if name in namespace:
            answers[f"{module}.{name}"] = (
                type(namespace[name]) is types.BuiltinFunctionType
            )
sys.__stdout__.write(json.dumps([answers, missing]))
"""


def declared_functions(stub: str) -> list[str]:
    """The names of the functions `stub` declares outside of any class."""
    names: dict[str, None] = {}
    class_indents: list[int] = []
    for line in stub.splitlines():
        # a closing bracket is the end of a header, not of what the header opened
        if not (text := line.lstrip()) or text.startswith((")", "]")):
            continue
        indent = len(line) - len(text)
        while class_indents and class_indents[-1] >= indent:
            class_indents.pop()
        if not (found := DEFINITION.match(line)):
            continue
        if found[1] != "def":
            class_indents.append(indent)
        elif not class_indents:
            names[found[2]] = None
    return list(names)


def ask(
    interpreter: str, declared: dict[str, list[str]]
) -> tuple[dict[str, bool], list[str]]:
    """Whether each of the `declared` functions `interpreter` has is a builtin one, and the modules
    it doesn't have."""
    probe = subprocess.run(
        [interpreter, "-I", "-c", PROBE],
        input=json.dumps({"declared": declared, "attributes": ATTRIBUTES}),
        capture_output=True,
        text=True,
        check=True,
    )
    answers, missing = json.loads(probe.stdout)
    return answers, missing


def main() -> None:
    interpreters = sys.argv[1:]
    if not interpreters:
        sys.exit(__doc__)

    declared: dict[str, list[str]] = {}
    for path in sorted(STDLIB.rglob("*.byi")):
        parts = path.relative_to(STDLIB).with_suffix("").parts
        module = ".".join(parts[:-1] if parts[-1] == "__init__" else parts)
        if module not in SKIPPED and (names := declared_functions(path.read_text())):
            declared[module] = names

    answers: dict[str, set[bool]] = {}
    unseen = set(declared)
    with ThreadPoolExecutor() as pool:
        for answer, missing in pool.map(
            ask, interpreters, [declared] * len(interpreters)
        ):
            unseen &= set(missing)
            for name, is_builtin in answer.items():
                answers.setdefault(name, set()).add(is_builtin)

    known = {f"{module}.{name}" for module, names in declared.items() for name in names}
    listed = set(TABLE.read_text().split()) if TABLE.exists() else set()
    kept = {name for name in listed & known if name not in answers}
    builtin = {name for name, seen in answers.items() if seen == {True}}
    TABLE.write_text("".join(f"{name}\n" for name in sorted(builtin | kept)))

    differing = sorted(name for name, seen in answers.items() if len(seen) > 1)
    print(f"{len(builtin)} builtin, {len(kept)} kept, of {len(known)} declared")
    print(f"left out, as interpreters differ: {', '.join(differing) or 'none'}")
    print(f"modules no interpreter has: {', '.join(sorted(unseen)) or 'none'}")


if __name__ == "__main__":
    main()
