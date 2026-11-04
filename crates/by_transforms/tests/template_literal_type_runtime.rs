//! Runtime test for a template literal type written inside an f-string value, such as the type a
//! `cast` names or the type argument of a specialization the program calls.
//!
//! The lowering writes the `Literal[...]` the checker resolved the type to into the replacement
//! field it stands in, and before python 3.12 that field can hold neither a backslash nor the quote
//! of the f-string around it. Whether what it wrote parses is python's to say, so the program is
//! transpiled for the interpreter that runs it, which a run pinned to 3.11 makes an old one

use std::process::Command;

use by_transforms::{Config, PythonVersion, transpile};

mod common;
mod interpreters;
use common::python;

/// `tag` reuses its f-string's quote inside the template literal type, which the lowering leaves
/// none of. `told` reads the literal type back from what python was told, and `arrow` and
/// `in_field` read it back from a callable type, which is written whole
const PROGRAM: &str = r#"
from typing import cast, get_args

def tag(value: object) -> str:
    return f"<{cast(f"v{1 | 2}", value)}>"

def told() -> str:
    return f"{get_args(get_args(list[f'a{1 | 2}b'])[0])}"

def arrow() -> str:
    parameters, returns = get_args(get_args(list[(f'a{1 | 2}') -> f'b{3}'])[0])
    return f"{get_args(parameters[0])} {get_args(returns)}"

def in_field() -> str:
    return f"{get_args(get_args(get_args(list[(f'a{1 | 2}') -> None])[0])[0][0])}"

assert tag("v1") == "<v1>"
assert told() == "('a1b', 'a2b')", told()
assert arrow() == "('a1', 'a2') ('b3',)", arrow()
assert in_field() == "('a1', 'a2')", in_field()
assert cast((f'a{1 | 2}') -> None, print) == print
print("ok")
"#;

#[test]
fn a_template_literal_type_in_an_f_string_value_is_written_as_its_literal_type() {
    let Some(python) = python(PythonVersion::PY39) else {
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
        "transpiled program failed on {python}:\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
}
