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
from _basedpython_extensions import LiteralRange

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
from _basedpython_extensions import LiteralRange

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
from _basedpython_extensions import LiteralRange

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
from _basedpython_extensions import LiteralRange

def test[T](x: object) -> bool:
    return x is T

class Out[out T]:
    def __init__(self, v: T):
        pass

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

/// a type argument solved to a range records the range rather than `int`, and a test or a checked
/// cast against a specialization holding a range checks the range: a value recording `int` fits
/// neither, as it fits neither to the checker. a protocol member specialized to a range is checked
/// against the range a reified annotation evaluates to
const SOLVED_RANGE_PROGRAM: &str = r#"
import pickle
from typing import Protocol
from _basedpython_extensions import LiteralRange

class A[T]:
    def __init__(self, v: T):
        self.v = v

def is_a(x: object) -> bool:
    return x is A[LiteralRange[0, 3]]

def casts(x: object) -> bool:
    try:
        x cast! A[LiteralRange[0, 3]]
    except TypeError:
        return False
    return True

def r() -> LiteralRange[0, 3]:
    return 1

assert is_a(A[LiteralRange[0, 3]](2))
assert is_a(A(r())), "the solved type argument is the range"
assert not is_a(A[int](99))
assert not is_a(A[LiteralRange[0, 4]](2))
assert casts(A[LiteralRange[0, 3]](2))
assert not casts(A[int](99))
assert is_a(pickle.loads(pickle.dumps(A(r())))), "a recorded range survives pickling"

def is_pair(x: object) -> bool:
    return x is tuple[LiteralRange[0, 3], str]

assert is_pair((1, "a"))
assert not is_pair((99, "a"))
assert not is_pair((True, "a"))

class Out[out T]:
    def __init__(self, v: T):
        pass

def fits(x: object) -> bool:
    return x is Out[LiteralRange[0, 10]]

assert fits(Out[LiteralRange[2, 5]](3))
assert fits(Out[1](1))
assert not fits(Out[LiteralRange[0, 99]](3))
assert not fits(Out[int](3))
assert not fits(Out[True](True))

class Getter[T](Protocol):
    def get(self) -> T: ...

class Holder[in out T](Protocol):
    a: T

class GetsSmall:
    def get(self) -> LiteralRange[1, 3]:
        return 1

class GetsInt:
    def get(self) -> int:
        return 99

class HoldsSmall:
    a: LiteralRange[0, 3] = 1

class HoldsInt:
    a: int = 99

def gets(x: object) -> bool:
    return x is Getter[LiteralRange[0, 3]]

def holds(x: object) -> bool:
    return x is Holder[LiteralRange[0, 3]]

assert gets(GetsSmall()), "a method return is covariant"
assert not gets(GetsInt())
assert holds(HoldsSmall()), "an invariant member is exact"
assert not holds(HoldsInt())

print("ok")
"#;

#[test]
fn a_type_argument_solved_to_a_range_records_the_range() {
    let Some(python) = python(PythonVersion::PY39) else {
        return;
    };
    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    run_program(&python, SOLVED_RANGE_PROGRAM, &config);
}

/// a program's own `_by_int_range` is its own, and a range type argument still reaches the
/// helper that makes the range
const OWN_INT_RANGE_NAME_PROGRAM: &str = r#"
from _basedpython_extensions import LiteralRange

_by_int_range = 5

class A[T]:
    def __init__(self, v: T):
        self.v = v

def r() -> LiteralRange[0, 3]:
    return 1

def is_a(x: object) -> bool:
    return x is A[LiteralRange[0, 3]]

assert is_a(A(r()))
assert not is_a(A[int](99))
assert _by_int_range == 5
print("ok")
"#;

#[test]
fn a_program_may_use_the_name_of_the_helper_that_makes_a_range() {
    let Some(python) = python(PythonVersion::PY39) else {
        return;
    };
    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    run_program(&python, OWN_INT_RANGE_NAME_PROGRAM, &config);
}

/// a module that both imports `LiteralRange` and checks a value against a range is given the
/// runtime's range once: the definitions the soundness check needed are the ones
/// `_ByLiteralRange` reads, so a range is the same object whichever made it, and pickles as a
/// call of the one `_by_int_range`
const ONE_RANGE_RUNTIME_PROGRAM: &str = r#"
import pickle
from typing import Any
from _basedpython_extensions import LiteralRange

def f(a: Any) -> LiteralRange[0, 3]:
    return a

class A[T]:
    def __init__(self, v: T):
        self.v = v

def is_a(x: object) -> bool:
    return x is A[LiteralRange[0, 3]]

assert f(1) == 1
assert is_a(A(f(2)))
small = LiteralRange[0, 3]
assert pickle.loads(pickle.dumps(small)) === small
print("ok")
"#;

#[test]
fn a_module_is_given_the_range_runtime_once() {
    let Some(python) = python(PythonVersion::PY39) else {
        return;
    };
    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    let transpiled =
        transpile(ONE_RANGE_RUNTIME_PROGRAM, &config).expect("transpile should succeed");
    for definition in [
        "class _ByIntRange(",
        "_by_int_ranges = ",
        "def _by_int_range(",
    ] {
        assert_eq!(
            transpiled.matches(definition).count(),
            1,
            "`{definition}` in:\n{transpiled}"
        );
    }
    assert!(!transpiled.contains("_by_int_range2"), "{transpiled}");
    run_program(&python, ONE_RANGE_RUNTIME_PROGRAM, &config);
}

/// a reified type parameter solved to a range holds the range
const SOLVED_RANGE_IN_A_CELL_PROGRAM: &str = r#"
from _basedpython_extensions import LiteralRange

def r() -> LiteralRange[0, 3]:
    return 1

def solved[reified T](t: T, x: object) -> bool:
    return x is T

def first[reified T](t: T, x: object) -> T:
    if x is T:
        return x
    return t

assert solved(r(), 2)
assert not solved(r(), 7)
assert not solved(r(), True)
assert first(r(), 7) == 1
assert first(r(), 2) == 2
print("ok")
"#;

/// reifying a type parameter needs python 3.12
#[test]
fn a_reified_type_parameter_solved_to_a_range_holds_the_range() {
    let Some(python) = python(PythonVersion::PY312) else {
        return;
    };
    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    run_program(&python, SOLVED_RANGE_IN_A_CELL_PROGRAM, &config);
}

/// `range` is generic in the checker but cannot be subscripted at runtime, so a program that
/// writes `range[...]`, as an annotation evaluated at runtime or as a value, and tests or casts
/// against `range` runs all the same. `range[int]`, every range, is spelled `range` wherever the
/// lowering writes it: as a cast's target, a protocol member's type, or a solved type argument
const GENERIC_RANGE_PROGRAM: &str = r#"
from collections.abc import Iterable
from typing import Protocol
from _basedpython_extensions import LiteralRange

def total(r: range[LiteralRange[0, 10]]) -> int:
    return sum(r)

def first[T](xs: Iterable[T]) -> T:
    for x in xs:
        return x
    raise ValueError

class Holder:
    digits: range[LiteralRange[0, 10]]

class HasRange(Protocol):
    r: range

class Has:
    r: range = range(3)

class Box[T]:
    def __init__(self, t: T):
        self.t = t

def has_range(x: object) -> bool:
    return x is HasRange

def is_box_of_range(x: object) -> bool:
    return x is Box[range]

def to_range(x: object) -> range[int]:
    return x cast! range[int]

def maybe_range(x: object) -> range | None:
    return x cast? range

every_range = range[int]
assert total(range(10)) == 45
assert first(range(3, 5)) == 3
assert range(3) is range
assert range(3) is range[int]
assert not ([1] is range)
assert has_range(Has())
assert not has_range(1)
assert is_box_of_range(Box(range(3)))
assert is_box_of_range(Box[range[int]](range(3)))
assert not is_box_of_range(Box(3))
assert to_range(range(2)) == range(2)
assert maybe_range(range(2)) == range(2)
assert maybe_range([1]) is None
try:
    to_range([1])
    raise AssertionError("a list was cast to a range")
except TypeError:
    pass
print("ok")
"#;

#[test]
fn a_program_writing_a_specialized_range_runs() {
    let Some(python) = python(PythonVersion::PY39) else {
        return;
    };
    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    run_program(&python, GENERIC_RANGE_PROGRAM, &config);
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
