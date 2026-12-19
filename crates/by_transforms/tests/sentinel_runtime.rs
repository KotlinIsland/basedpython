//! runtime test for `sentinel A`, used as python uses a sentinel: as a parameter's default, in
//! the parameter's annotation, tested with `is`, and as a reified type argument. a type test
//! against a sentinel is the identity test the runtime makes, as the checker reads it
//! (`basedpython_sentinel.md`), so the program runs on the builtin of python 3.15 and on the
//! `typing_extensions` polyfill before it. one declared in a class body pickles, being named by
//! the classes it stands in

use std::process::Command;

use by_transforms::{Config, PythonVersion, transpile};

mod common;
mod interpreters;

const PROGRAM: &str = r#"
sentinel MISSING

def f(x: int | MISSING = MISSING) -> int:
    if x is MISSING:
        return 0
    return x

def g(x: object) -> str:
    if x is not MISSING:
        return "set"
    return "missing"

def h(x: object) -> bool:
    return x is int | MISSING

def holds[reified T](x: object) -> bool:
    return x is T

def taken[reified T](x: object) -> T:
    return x cast! T

assert g(MISSING) == "missing" and g(None) == "set"
assert holds[MISSING](MISSING) and not holds[MISSING](None)
assert holds[int | MISSING](MISSING) and holds[int | MISSING](3) and not holds[int | MISSING]("a")
assert taken[MISSING](MISSING) is MISSING
assert h(MISSING) and h(3) and not h("a")
print(f(), f(3))
"#;

/// the polyfill is `typing_extensions.Sentinel`, from `typing_extensions` 4.14, and a reified
/// type parameter needs python 3.12
#[test]
fn a_sentinel_is_a_default_an_annotation_and_an_identity_test() {
    let Some(interpreter) = common::python_with(
        PythonVersion::PY312,
        "import sys\nif sys.version_info < (3, 15): from typing_extensions import Sentinel",
        "with `typing_extensions` 4.14 or later before 3.15",
    ) else {
        return;
    };
    let config = Config {
        min_version: interpreter.version,
        ..Config::default()
    };
    let transpiled = transpile(PROGRAM, &config).expect("transpile should succeed");
    let output = Command::new(&interpreter.command)
        .arg("-c")
        .arg(&transpiled)
        .output()
        .expect("failed to spawn python");
    assert!(
        output.status.success(),
        "failed on {interpreter}:\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "0 3");
}

/// a sentinel and a `newtype` declared in a class body, named by the classes they stand in,
/// which is what pickle finds a class attribute by
const PICKLED: &str = r#"
import pickle

class A:
    sentinel B
    newtype N = int

    class Inner:
        sentinel C

for value in (A.B, A.N, A.Inner.C):
    assert id(pickle.loads(pickle.dumps(value))) == id(value), value
print(A.B, A.Inner.C)
"#;

/// the polyfill pickles from `typing_extensions` 4.16
#[test]
fn a_sentinel_in_a_class_body_pickles() {
    let Some(interpreter) = common::python_with(
        PythonVersion::PY310,
        "import pickle, sys\nif sys.version_info < (3, 15):\n    from typing_extensions import \
         Sentinel\n    S = Sentinel('S')\n    assert pickle.loads(pickle.dumps(S)) is S",
        "with `typing_extensions` 4.16 or later before 3.15",
    ) else {
        return;
    };
    let config = Config {
        min_version: interpreter.version,
        ..Config::default()
    };
    let transpiled = transpile(PICKLED, &config).expect("transpile should succeed");
    let output = Command::new(&interpreter.command)
        .arg("-c")
        .arg(&transpiled)
        .output()
        .expect("failed to spawn python");
    assert!(
        output.status.success(),
        "failed on {interpreter}:\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "A.B A.Inner.C"
    );
}
