//! runtime test for the early exits a statement expression lowers to, and the one
//! `^` lowers to
//!
//! `x = value or return`, `x = value ?? raise E()` and `x = a if c else raise E()`
//! lower to statements: each operand is evaluated into a temporary on a line of its
//! own, and the diverging branch becomes the body of an `if`. `x = value^` evaluates
//! its operand into a temporary the same way, ahead of a guard that returns it when
//! it is absent. the transform's unit
//! tests assert on the lowered *text*; this test runs it. an operand the source wrote
//! over several lines, inside parentheses that are not part of its own range, has to
//! keep a grouping when it moves onto its own line — without one, its second line
//! either fails to parse or parses as a statement of its own, and the program quietly
//! computes something else
//!
//! an anonymous `def` lowers to a `def` of its own, named after the statement expression's
//! temporary, which the statement then reads. this test runs every form of one: as a declared
//! name's value, a returned closure, a method, a branch's value and a subscript's value, and a
//! generic one, which python 3.12 is the first to run, on its own
//!
//! no third-party packages are needed, so the program is transpiled for whichever interpreter
//! runs it; if none is found the test skips, and says so, rather than fails

use std::process::Command;

use by_transforms::{Config, PythonVersion, transpile};

mod common;
mod interpreters;
use common::{python, run_source};
use interpreters::Interpreter;

/// operands written over several lines, one per early-exit form
const MULTI_LINE_OPERANDS: &str = r#"
class Units:
    def __init__(self, n: int):
        self.n = n

    def of_type(self, *types: int) -> Units:
        return self

    def excluding(self, n: int) -> Units:
        return Units(self.n - n)

    def __bool__(self) -> bool:
        return self.n > 0

# a parenthesised method chain, one link per line
def army(units: Units, types: list[int]) -> int:
    var chosen = (
        units.of_type(*types)
        .excluding(1)
        .excluding(1)
    ) or return -1
    return chosen.n

assert army(Units(5), [1]) == 3, "a present chain is the value"
assert army(Units(2), [1]) == -1, "an empty chain returns"

# a continuation line that reads as a statement on its own: `+ 1` is a unary plus
def doubled(a: int) -> int:
    x = (
        a
        + 1
    ) or return 0
    return x * 2

assert doubled(1) == 4, "the whole operand is the value, not its first line"
assert doubled(-1) == 0

# `and return` takes the same path
def zero(a: int) -> str:
    x = (
        a
        - 1
    ) and return "nonzero"
    return f"zero {x}"

assert zero(1) == "zero 0" and zero(3) == "nonzero"

# `or raise`
def size(xs: list[int]) -> int:
    n = (len(xs)
         + 0) or raise ValueError("empty")
    return n

assert size([1, 2]) == 2
try:
    _ = size([])
except ValueError:
    pass
else:
    raise AssertionError("an empty list raises")

# `?? raise` with an operand that is a chain of attribute reads
class Node:
    def __init__(self, value: int?):
        self.value = value
        self.inner = self

def value_of(node: Node) -> int:
    v = (
        node
        .inner
        .value
    ) ?? raise KeyError("absent")
    return v

assert value_of(Node(4)) == 4
try:
    _ = value_of(Node(None))
except KeyError:
    pass
else:
    raise AssertionError("an absent value raises")

# a conditional expression whose test and value both span lines
def positive(a: int) -> int:
    x = (
        a
        + 1
    ) if (
        a
        > 0
    ) else raise ValueError(a)
    return x

assert positive(1) == 2, "the value is the whole operand"
try:
    _ = positive(-1)
except ValueError:
    pass
else:
    raise AssertionError("a failed test raises")

print("ok")
"#;

/// a `^` operand written over several lines
const PROPAGATE_MULTI_LINE: &str = r#"
class Node:
    def __init__(self, value: int?):
        self.value = value
        self.inner = self

def incremented(node: Node) -> int?:
    x = (
        node
        .inner
        .value
    )^
    return x + 1

assert incremented(Node(3)) == 4
assert incremented(Node(None)) is None

print("ok")
"#;

/// an anonymous `def` in each position it can be written in
const ANONYMOUS_FUNCTIONS: &str = r#"
import asyncio

let a = def (x: int) -> int:
    y = x + 1
    return y * 2

assert a(1) == 4

def make_adder(n: int) -> (int) -> int:
    return def (x: int) -> int:
        return x + n

assert make_adder(2)(3) == 5, "a returned anonymous function closes over its scope"

let ident = def [T](x: T) -> T:
    return x

assert ident("s") == "s"

let double = def (x: int) -> int: return x * 2

assert double(4) == 8

let fetch = async def (x: int) -> int:
    await asyncio.sleep(0)
    return x

assert asyncio.run(fetch(6)) == 6

class C:
    size: int = 3
    area = def (self) -> int:
        return self.size * self.size

assert C().area() == 9, "an anonymous function in a class body is a method"

let fact = def (n: int) -> int:
    return 1 if n <= 1 else n * fact(n - 1)

assert fact(5) == 120

def pick(k: int) -> (int) -> int:
    return match k:
        case 1:
            def (x: int) -> int:
                return x + 1
        case _:
            def (x: int) -> int:
                return x - 1

assert pick(1)(1) == 2 and pick(2)(1) == 0, "each branch defines its own function"

table: dict[str, () -> str] = {}
table["k"] = def () -> str:
    return "k"

assert table["k"]() == "k"

def closures() -> list[int]:
    fns: list[() -> int] = []
    for i in [1, 2, 3]:
        let f = def () -> int:
            return i
        fns.append(f)
    return [fn() for fn in fns]

assert closures() == [1, 2, 3], "each iteration's anonymous function sees its own target"

from typing import Protocol, runtime_checkable

@runtime_checkable
class HasArea(Protocol):
    def area(self) -> int: ...
    def name(self) -> str: ...

class Square:
    def area(self) -> int:
        return 4
    name = def (self) -> str:
        return "square"

assert isinstance(Square(), HasArea), "a class has no member beyond the name it binds"
assert not hasattr(Square, "__by_stmt_expr_0__")

print("ok")
"#;

/// an anonymous `def` with type parameters, which it forwards into a specialization through the
/// native pep 695 parameter list
const GENERIC_ANONYMOUS_FUNCTION: &str = r#"
class Box[T]:
    def __init__(self, v: T):
        self.v = v
    map = def [U](self, f: (T) -> U) -> Box[U]:
        return Box(f(self.v))

assert Box(1).map(str).v == "1", "a generic anonymous method names its class ahead of it"

print("ok")
"#;

/// statements that lower to several, each on the line of the clause it belongs to
const SHARED_LINES: &str = r#"
def first(limit: int) -> int:
    var i = 0
    return while i < 5:
        i += 1
        if i == limit: break i * 10
    else: -1

assert [first(n) for n in [1, 3, 5, 9]] == [10, 30, 50, -1], "the loop ends where the test holds"

def by_clause(kind: str) -> str:
    return for word in ["a", "b", "c", "d"]:
        if kind == "none": pass
        elif kind == word: break "elif " + word
        else:
            try:
                if word == "d": raise ValueError(word)
            except ValueError: word = "last"; break word
    else: "exhausted"

assert by_clause("a") == "elif a"
assert by_clause("c") == "elif c"
assert by_clause("z") == "last"
assert by_clause("none") == "exhausted"

def whole_loop(xs: list[int]) -> int:
    return for x in xs: break x
    else: 0

assert whole_loop([7, 8]) == 7
assert whole_loop([]) == 0

def exits(check: bool, n: int?) -> int:
    var value = 1
    if check: value = n ?? return -1
    return value

assert exits(False, None) == 1, "the operand is only read where the test holds"
assert exits(True, None) == -1
assert exits(True, 5) == 5

def branch(check: bool, a: int, b: int) -> int:
    let value = if check:
        a or b or raise ValueError()
    else: 3
    return value

assert [branch(True, 0, 7), branch(True, 5, 7), branch(False, 0, 0)] == [7, 5, 3]

class Reading:
    raw: int? = 3
    let checked: int
        get(): return self.raw ?? raise ValueError()

assert Reading().checked == 3

def total(xs: list[int?]) -> int:
    var sum = 0
    for x in xs: n = x ?? continue; sum += n
    return sum

assert total([1, None, 2]) == 3, "both statements stay in the loop"

def propagated(check: bool, n: int?) -> int?:
    var value = 1
    if check: value = abs(n^)
    return value

assert propagated(False, None) == 1
assert propagated(True, None) is None
assert propagated(True, -4) == 4

print("ok")
"#;

fn run(python: &Interpreter, program: &str) {
    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    let transpiled = transpile(program, &config).expect("transpile should succeed");
    let output = run_source(&mut Command::new(&python.command), &transpiled);

    assert!(
        output.status.success(),
        "transpiled program failed on {python}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
}

#[test]
fn an_operand_written_over_several_lines_keeps_its_grouping() {
    let Some(python) = python(PythonVersion::PY39) else {
        return;
    };
    run(&python, MULTI_LINE_OPERANDS);
}

#[test]
fn a_propagated_operand_written_over_several_lines_keeps_its_grouping() {
    let Some(python) = python(PythonVersion::PY39) else {
        return;
    };
    run(&python, PROPAGATE_MULTI_LINE);
}

#[test]
fn an_anonymous_def_runs_in_every_position() {
    let Some(python) = python(PythonVersion::PY39) else {
        return;
    };
    run(&python, ANONYMOUS_FUNCTIONS);
}

#[test]
fn a_generic_anonymous_def_runs() {
    let Some(python) = python(PythonVersion::PY312) else {
        return;
    };
    run(&python, GENERIC_ANONYMOUS_FUNCTION);
}

#[test]
fn a_statement_that_lowers_to_several_stays_in_the_clause_it_shares_a_line_with() {
    let Some(python) = python(PythonVersion::PY39) else {
        return;
    };
    run(&python, SHARED_LINES);
}
