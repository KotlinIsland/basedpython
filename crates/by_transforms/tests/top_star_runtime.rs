//! runtime test for `X[*]`, the top materialization of a generic, which lowers to `Top[X[Any]]`
//!
//! the marker has no python spelling, and a type that holds one is written in many places the
//! subscript itself does not stand: the body of a class a typed dict literal or an inline
//! protocol is hoisted to, an operator of a type, a callable or a tuple type, a bound. left as
//! written there, the marker either fails the transpile or, inside a string annotation, raises
//! `SyntaxError` the moment `typing.get_type_hints` reads it, with `by check` clean. so every one
//! is read back here, and each `Top[X]` is asked for the `X` it was written around

mod common;
mod interpreters;

use std::process::Command;

use by_transforms::{Config, PythonVersion, transpile};

const PROGRAM: &str = r#"
import typing
from typing import Any


def hints(of: object) -> dict[str, Any]:
    return typing.get_type_hints(of)


def top_of(hint: object) -> object:
    return typing.get_args(hint)[0]


def typed_dict(a: {"x": list[*]}):
    pass


def inline_protocol(a: protocol(x: list[*])):
    pass


def operators(a: dict[int & *, str], b: dict[-*, str], c: dict[str, int] & list[*]):
    pass


def callables(a: (list[*]) -> int, b: (x: list[*], y: int) -> int):
    pass


def tuples(a: (list[*], int), b: (x: list[*], y: int)):
    pass


def bounded[T: (list[*], int)](t: T) -> T:
    return t


def variadic(*args: *tuple[int, *]) -> int:
    return len(args)


items = list[Any]

assert top_of(hints(hints(typed_dict)["a"])["x"]) == items, "typed dict field"
assert top_of(hints(hints(inline_protocol)["a"])["x"]) == items, "protocol member"

a, b, c = (hints(operators)[name] for name in "abc")
assert typing.get_args(top_of(a))[1] === str, "inside an intersection"
assert top_of(b) == dict[Any, str], "inside a negation"
assert top_of(typing.get_args(c)[1]) == items, "an intersection's arm"

a, b = (hints(callables)[name] for name in "ab")
assert top_of(typing.get_args(a)[0][0]) == items, "a callable's parameter"
assert top_of(hints(b.__call__)["x"]) == items, "a callable protocol's parameter"

a, b = (hints(tuples)[name] for name in "ab")
assert top_of(typing.get_args(a)[0]) == items, "a tuple's element"
assert top_of(hints(b)["x"]) == items, "a named tuple's field"

assert top_of(typing.get_args(hints(bounded)["t"].__bound__)[0]) == items, "a bound"

assert variadic(1, "a") == 2, "an unpacked variadic"
assert "args" in hints(variadic), "an unpacked variadic"
print("ok")
"#;

#[test]
fn a_top_star_reads_back_wherever_a_type_holds_it() {
    let Some(python) =
        common::python_with_typing_extensions_below(PythonVersion::PY39, PythonVersion::PY312)
    else {
        return;
    };
    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    let transpiled = transpile(PROGRAM, &config).expect("transpile should succeed");
    let output = Command::new(&python.command)
        .arg("-c")
        .arg(&transpiled)
        .output()
        .expect("failed to spawn python");
    assert!(
        output.status.success(),
        "failed on {python}:\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
}
