//! Runtime test for the soundness checks made against an integer range, `LiteralRange[start, stop]`.
//!
//! A range holds the exact ints from `start` up to `stop`, so its check refuses an int outside the
//! ends, a `bool` and an instance of an `int` subclass, as the checker does. What the check accepts
//! is python's to say, so the program runs on a real interpreter.

use std::process::Command;

use by_transforms::{Config, PythonVersion, SoundnessPositions, transpile};

mod common;
mod interpreters;
use common::python;

/// each check raises `TypeError` for a value outside the range, wherever the value is checked: a
/// parameter, an annotated assignment, a return, each element a loop draws, and the arm of a union
const SOUNDNESS_PROGRAM: &str = r#"
from typing import Any
from ty_extensions import LiteralRange

class MyInt(int):
    pass

def parameter(x: LiteralRange[0, 10]) -> object:
    return x

def assigned(a: Any) -> object:
    y: LiteralRange[0, 3] = a
    return y

def returned(a: Any) -> LiteralRange[0, 3] | str:
    return a

def open_below(a: Any) -> LiteralRange[None, 0]:
    return a

def drawn(xs: list[LiteralRange[0, 3]]) -> object:
    for x in xs:
        pass
    return xs

def refused(check: (Any) -> object, value: Any) -> bool:
    try:
        check(value)
    except TypeError:
        return True
    return False

for check in [parameter, assigned, returned]:
    assert not refused(check, 0), check
    assert not refused(check, 2), check
    assert refused(check, 99), check
    assert refused(check, -1), check
    assert refused(check, True), check
    assert refused(check, MyInt(1)), check
assert not refused(parameter, 9)
assert refused(parameter, 10)
assert not refused(returned, "s")
assert not refused(open_below, -5)
assert refused(open_below, 0)
assert not refused(drawn, [0, 2])
assert refused(drawn, [0, 50])
assert refused(drawn, [True])
print("ok")
"#;

#[test]
fn a_soundness_check_of_a_range_tests_its_values() {
    let Some(python) = python(PythonVersion::PY39) else {
        return;
    };
    let config = Config {
        min_version: python.version,
        soundness: SoundnessPositions::all(),
        ..Config::default()
    };
    let transpiled = transpile(SOUNDNESS_PROGRAM, &config).expect("transpile should succeed");
    let output = common::run_source(&mut Command::new(&python.command), &transpiled);
    assert!(
        output.status.success(),
        "transpiled program failed on {python}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
}
