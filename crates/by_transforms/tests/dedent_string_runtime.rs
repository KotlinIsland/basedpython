//! Runtime tests for dedented strings: python has to hold the text a dedented string does, and the
//! basedpython a python string is reversed to has to hold the text python gave it

use std::process::Command;

use by_transforms::{Config, PythonVersion, reverse_transpile, transpile};

mod common;
mod interpreters;
use common::python;
use interpreters::Interpreter;

fn config(python: &Interpreter) -> Config {
    Config {
        min_version: python.version,
        ..Config::default()
    }
}

/// what `program` prints
fn printed(python: &Interpreter, program: &str) -> String {
    let path = tempfile::Builder::new()
        .suffix(".py")
        .tempfile()
        .expect("a file for the program");
    std::fs::write(path.path(), program).expect("the program is written");
    let output = Command::new(&python.command)
        .arg(path.path())
        .output()
        .expect("failed to spawn python");
    assert!(
        output.status.success(),
        "program failed on {python}:\n--- stderr ---\n{}\n--- program ---\n{program}",
        String::from_utf8_lossy(&output.stderr),
    );
    String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
}

/// asserts the basedpython `program` prints `expected`, however its lines end
fn prints(program: &str, expected: &str) {
    let Some(python) = python(PythonVersion::PY310) else {
        return;
    };
    for ending in ["\n", "\r\n", "\r"] {
        let program = program.replace('\n', ending);
        let transpiled = transpile(&program, &config(&python)).expect("transpile should succeed");
        assert_eq!(printed(&python, &transpiled), expected, "{program:?}");
    }
}

/// asserts python prints the same of `program` as of what it is reversed to
fn round_trips(program: &str, at_least: PythonVersion) {
    let Some(python) = python(at_least) else {
        return;
    };
    let expected = printed(&python, program);
    for program in [program.to_owned(), program.replace('\n', "\r\n")] {
        let reversed =
            reverse_transpile(&program, &config(&python)).expect("reverse should succeed");
        let transpiled = transpile(&reversed, &config(&python))
            .unwrap_or_else(|error| panic!("{reversed}: {error}"));
        assert_eq!(printed(&python, &transpiled), expected, "{reversed}");
    }
}

#[test]
fn a_dedented_string_holds_its_text_however_its_lines_end() {
    prints(
        "text = \"\"\"\n    a\n   \n      b\\\n    c\n    \"\"\"\nprint(ascii(text))\n\
         raw = r\"\"\"\n    \\d\n\n    \\\n    \"\"\"\nprint(ascii(raw))\n\
         field = f\"\"\"\n    a {'''p\n  q'''}\n\n    {1 +\n1} b\n    \"\"\"\nprint(ascii(field))\n",
        "'a\\n\\n  bc'\n'\\\\d\\n\\n\\\\'\n'a p\\n  q\\n\\n2 b'\n",
    );
}

/// what is left of a blank line is its line ending, which a `\r` ending the line before it does
/// not read as its own
#[test]
fn a_blank_line_after_a_lone_carriage_return_keeps_its_newline() {
    let Some(python) = python(PythonVersion::PY310) else {
        return;
    };
    for (body, expected) in [
        (
            "text = \"\"\"\n    a\r   \n    b\n    \"\"\"\n",
            "'a\\n\\nb'\n",
        ),
        (
            "text = r\"\"\"\n    \\\r   \n    b\n    \"\"\"\n",
            "'\\\\\\n\\nb'\n",
        ),
        (
            "text = f\"\"\"{'''\n    a\r   \n    b\n    '''}\"\"\"\n",
            "'a\\n\\nb'\n",
        ),
    ] {
        let program = format!("{body}print(ascii(text))\n");
        let transpiled = transpile(&program, &config(&python)).expect("transpile should succeed");
        assert_eq!(printed(&python, &transpiled), expected, "{program:?}");
    }
}

/// before 3.12 a dedented string in a replacement field has no line continuation and may be
/// written as its code points
#[test]
fn a_dedented_string_in_a_field_holds_its_text_however_its_lines_end() {
    prints(
        "y: int? = None\n\
         text = f\"\"\"{'''\n    a\n      it's'\n    '''}|{'''\n    b\n\n    c\n    '''}\"\"\"\n\
         print(ascii(text))\n\
         nested = f\"\"\"{f'''\n    a {y ?? 2\n      }\n\n    b''\n    '''}\"\"\"\n\
         print(ascii(nested))\n",
        "\"a\\n  it's'|b\\n\\nc\"\n\"a 2\\n\\nb''\"\n",
    );
}

/// the text a `=` field prints is read with every line ending a newline, as python reads it
#[test]
fn a_field_prints_its_text_however_its_lines_end() {
    prints(
        "y: int? = None\ntext = f\"\"\"{(y ??\n 2) = }\"\"\"\nprint(ascii(text))\n",
        "'(y ??\\n 2) = 2'\n",
    );
}

#[test]
fn a_reversed_string_holds_its_text() {
    round_trips(
        r#"
x = None
text = f"""\
a {'''p
q'''} b\
"""
print(ascii(text))
plain = """
    hello
    """
print(ascii(plain))
raw = r"""
    \d
    """.strip("\n")
print(ascii(raw))
field = rf"""
    \{x}
    """
print(ascii(field))
deep = """
  a
    """
print(ascii(deep))
dbg = f"""\
a {1 +
 2 = } b\
"""
print(ascii(dbg))
shared = """\
  a
  b\
"""
print(ascii(shared))
blank = """\
a
  
b"""
print(ascii(blank))

def f():
    inner = """\
a
  b {"""
    return inner + f"""\
{x if x is not None else 1}
 c"""

print(ascii(f()))
"#,
        PythonVersion::PY310,
    );
}

#[test]
fn a_reversed_string_nested_in_a_field_holds_its_text() {
    round_trips(
        r#"
text = f"""\
outer {"""\
inner
  more\
"""} {"""
    kept
    """} end\
"""
print(ascii(text))
"#,
        PythonVersion::PY312,
    );
}
