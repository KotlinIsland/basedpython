//! Runtime tests for an integer range, `LiteralRange[start, stop]`: the soundness checks made
//! against one, what a written `LiteralRange[start, stop]` evaluates to, and what a type argument
//! solved to one records.
//!
//! A range holds the exact ints from `start` up to `stop`, so a test of one refuses an int outside
//! the ends, a `bool` and an instance of an `int` subclass, as the checker does. What a test
//! accepts is python's to say, so each program runs on a real interpreter.

use std::process::Command;

use by_transforms::{Config, PythonVersion, SoundnessPositions, transpile};

mod common;
mod interpreters;
use common::python;
use interpreters::Interpreter;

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
    run_program(&python, SOUNDNESS_PROGRAM, &config);
}

/// a written `LiteralRange[start, stop]` evaluates to the range itself, so `get_type_hints` tells
/// one range from another, and the range pickles
const WRITTEN_RANGE_PROGRAM: &str = r#"
import pickle
from typing import Literal, Optional, get_type_hints
from ty_extensions import LiteralRange

def f(
    a: LiteralRange[0, 3],
    b: LiteralRange[0, 4],
    c: Optional[LiteralRange[None, 0]],
    d: LiteralRange[5, 6],
) -> None:
    pass

hints = get_type_hints(f)
assert hints["a"] == LiteralRange[0, 3]
assert hints["a"] != hints["b"]
assert hints["c"] == Optional[LiteralRange[None, 0]]
assert hints["d"] == Literal[5], "a range of one value is that value's literal type"
assert isinstance(2, hints["a"]) and not isinstance(3, hints["a"])
assert not isinstance(True, hints["a"])
assert pickle.loads(pickle.dumps(hints["a"])) == hints["a"]
print("ok")
"#;

#[test]
fn a_written_range_evaluates_to_the_range() {
    let Some(python) = python(PythonVersion::PY39) else {
        return;
    };
    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    run_program(&python, WRITTEN_RANGE_PROGRAM, &config);
}

/// a type parameter holding a written range tests a value against the range's ends, and a value
/// recording one pickles
const WRITTEN_RANGE_IN_A_CELL_PROGRAM: &str = r#"
import pickle
from ty_extensions import LiteralRange

def test[T](x: object) -> bool:
    return x is T

assert test[LiteralRange[0, 3]](1)
assert not test[LiteralRange[0, 3]](3)
assert not test[LiteralRange[0, 3]](True)
assert test[LiteralRange[None, 0]](-5)

class A[T]:
    def __init__(self, v: T):
        self.v = v

copied = pickle.loads(pickle.dumps(A[LiteralRange[0, 3]](2)))
assert copied.v == 2
assert test[A[LiteralRange[0, 3]]](copied), "a recorded range survives pickling"
assert not test[A[LiteralRange[0, 4]]](copied)
print("ok")
"#;

/// reifying a type parameter needs python 3.12
#[test]
fn a_type_parameter_holding_a_written_range_tests_its_values() {
    let Some(python) = python(PythonVersion::PY312) else {
        return;
    };
    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    run_program(&python, WRITTEN_RANGE_IN_A_CELL_PROGRAM, &config);
}

/// a range relates to other type arguments as the checker says: under a covariant parameter it
/// fits a wider range and `int`, an int literal fits a range holding it, and the literals a range
/// holds are the same type as the range. each test reads its target out of a type parameter, which
/// holds the range as written
const RANGE_VARIANCE_PROGRAM: &str = r#"
from typing import Literal
from ty_extensions import LiteralRange

def test[T](x: object) -> bool:
    return x is T

class Out[out T]:
    def __init__(self, v: T):
        self.v = v

assert test[Out[LiteralRange[0, 10]]](Out[LiteralRange[2, 5]](3))
assert test[Out[LiteralRange[0, 10]]](Out[LiteralRange[2, 3]](2))
assert test[Out[LiteralRange[0, 10]]](Out[1](1))
assert test[Out[LiteralRange[0, 10]]](Out[LiteralRange[0, 5] | LiteralRange[5, 10]](3))
assert not test[Out[LiteralRange[0, 10]]](Out[LiteralRange[0, 99]](3))
assert not test[Out[LiteralRange[0, 10]]](Out[LiteralRange[None, 5]](3))
assert not test[Out[LiteralRange[0, 10]]](Out[int](3))
assert not test[Out[LiteralRange[0, 10]]](Out[True](True))
assert test[Out[int]](Out[LiteralRange[0, 3]](1))
assert test[Out[Literal[0, 1]]](Out[LiteralRange[0, 2]](1)), "the literals a range holds cover it"
assert not test[Out[Literal[0, 1]]](Out[LiteralRange[0, 3]](1))
assert test[Out[LiteralRange[None, 0] | LiteralRange[0, None]]](Out[LiteralRange[None, None]](1))

class Inv[T]:
    def __init__(self, v: T):
        self.v = v

assert test[Inv[Literal[0, 1]]](Inv[LiteralRange[0, 2]](1)), "a range is the literals it holds"
assert not test[Inv[Literal[0, 1]]](Inv[LiteralRange[0, 3]](1))
assert not test[Inv[int]](Inv[LiteralRange[0, 3]](1))
print("ok")
"#;

#[test]
fn a_range_type_argument_relates_as_the_checker_says() {
    let Some(python) = python(PythonVersion::PY312) else {
        return;
    };
    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    run_program(&python, RANGE_VARIANCE_PROGRAM, &config);
}

/// transpile `program` with `config` and run its module-level `assert`s on `python`
fn run_program(python: &Interpreter, program: &str, config: &Config) {
    let transpiled = transpile(program, config).expect("transpile should succeed");
    let output = common::run_source(&mut Command::new(&python.command), &transpiled);
    assert!(
        output.status.success(),
        "transpiled program failed on {python}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
}
