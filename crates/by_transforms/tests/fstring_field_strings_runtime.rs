//! Runtime tests for the strings a lowering writes of its own into a replacement field of an
//! f-string the python keeps: the member names a type test probes, the name a soundness check
//! waits for, the key a flexible keyword is passed under, the `Literal[...]` a folded type is.
//!
//! Before python 3.12 a replacement field can hold neither a backslash nor the quote of an
//! f-string around it, and one nested in f-strings of both quotes holds no quote at all. Each
//! program is transpiled for the interpreter that runs it, so a run pinned to 3.11 makes python
//! the judge of what was written

use std::process::Command;

use by_transforms::{Config, PythonVersion, transpile};

mod common;
mod interpreters;
use common::{python, run_source};

/// transpiles `program` for the interpreter that runs it and asserts it prints `ok`
fn runs(program: &str) {
    let Some(python) = python(PythonVersion::PY310) else {
        return;
    };
    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    let transpiled = transpile(program, &config).expect("transpile should succeed");
    // the program holds the runtime's helpers, past the 32 KiB windows allows a command line
    let output = run_source(&mut Command::new(&python.command), &transpiled);
    assert!(
        output.status.success(),
        "transpiled program failed on {python}:\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
}

/// a check in a function on a class declared further down waits for the class by its name
#[test]
fn a_soundness_check_names_the_class_it_waits_for() {
    runs(
        r#"
def first(xs: list[Cut]) -> str:
    return f"<{xs[0].name}>{f'{xs[0].name}'}"

class Cut:
    name: str

    def __init__(self, name: str):
        self.name = name

assert first([Cut("a")]) == "<a>a", first([Cut("a")])
print("ok")
"#,
    );
}

/// a structural type test names each member it probes, a conformance test the members the
/// conformance supplies, and a dispatch through the conformance the member it answers
#[test]
fn a_type_test_names_the_members_it_probes() {
    runs(
        r#"
from typing import Protocol

class Named(Protocol):
    name: str

protocol Show:
    def show(self) -> str

extension str(Show):
    override def show(self) -> str:
        return self

class Tag:
    name: str = "t"

def named(v: object) -> str:
    return f"{v is Named}|{f'{v is Named}'}"

def shows(v: object) -> str:
    return f"{v is Show}|{f'{v is Show}'}"

def shown(a: Show) -> str:
    return f"{a.show()}|{f'{a.show()}'}"

assert named(Tag()) == "True|True", named(Tag())
assert named(1) == "False|False", named(1)
assert shows("x") == "True|True", shows("x")
assert shown("y") == "y|y", shown("y")
print("ok")
"#,
    );
}

/// a literal type is tested against the string it stands for, and a template literal type
/// against the pattern of its strings, whatever quote the string holds
#[test]
fn a_type_test_compares_with_the_strings_of_the_type() {
    runs(
        r#"
type Color = "red"
type Quoted = "it's"
type Tagged = f"a{int}b"

def color(v: object) -> str:
    return f"{v is Color}|{f'{v is Color}'}|{v is Quoted}"

def tagged(v: object) -> str:
    return f"{v is Tagged}|{f'{v is Tagged}'}"

def checked(v: object) -> str:
    return f"{v cast! Color}|{f'{v cast! Color}'}"

assert color("red") == "True|True|False", color("red")
assert color("it's") == "False|False|True", color("it's")
assert tagged("a1b") == "True|True", tagged("a1b")
assert tagged("ab") == "False|False", tagged("ab")
assert checked("red") == "red|red", checked("red")
print("ok")
"#,
    );
}

/// a bytes literal type is tested against the bytes it stands for, whatever bytes they are: one
/// no quote can hold in the field is written as its bytes, never as a string
#[test]
fn a_type_test_compares_with_the_bytes_of_the_type() {
    runs(
        r#"
type Plain = b"q"
type Quoted = b"it's"
type Escaped = b"a\\b" | b"\x00" | b"\xff"

def plain(v: object) -> str:
    return f"{v is Plain}|{f'{v is Plain}'}|{f'{v is Quoted}'}"

def escaped(v: object) -> str:
    return f"{v is Escaped}|{f'{v is Escaped}'}"

def checked(v: object) -> str:
    return f"{v cast! Escaped!r}|{f'{v cast! Escaped!r}'}"

assert plain(b"q") == "True|True|False", plain(b"q")
assert plain("q") == "False|False|False", plain("q")
assert plain(b"it's") == "False|False|True", plain(b"it's")
assert escaped(b"a\\b") == "True|True", escaped(b"a\\b")
assert escaped(b"\x00") == "True|True", escaped(b"\x00")
assert escaped(b"\xff") == "True|True", escaped(b"\xff")
assert escaped(b"\xfe") == "False|False", escaped(b"\xfe")
assert escaped("\x00") == "False|False", escaped("\x00")
assert checked(b"\xff") == "b'\\xff'|b'\\xff'", checked(b"\xff")
print("ok")
"#,
    );
}

/// a keyword python cannot name is passed in a mapping under its name
#[test]
fn a_flexible_keyword_is_passed_under_its_name() {
    runs(
        r#"
def keys(**kwargs: int) -> str:
    return ",".join(kwargs)

assert f"{keys(foo.bar=1)}|{f'{keys(foo.bar=1)}'}" == "foo.bar|foo.bar"
print("ok")
"#,
    );
}

/// a folded type operation, the default of a type parameter left out of a keyword subscript and
/// a forward reference are written in the field with the quote its f-string leaves
#[test]
fn a_type_is_written_with_the_quote_its_f_string_leaves() {
    runs(
        r#"
from typing import cast, get_args

class Pair[T = "x", R = int]:
    pass

def folded() -> str:
    return f"{get_args(get_args(list['a' + 'b'])[0])}"

def casted(v: str) -> str:
    return f"{cast('a' + 'b', v)}"

def defaulted() -> str:
    return f"{get_args(get_args(Pair[R=str])[0])}"

assert folded() == "('ab',)", folded()
assert defaulted() == "('x',)", defaulted()
assert casted("ab") == "ab", casted("ab")
assert f"{list[Later]()}" == "[]"

class Later:
    pass

print("ok")
"#,
    );
}

/// a dedented literal in a replacement field holds the text it dedents to, with no line
/// continuation, which a field before 3.12 cannot hold
#[test]
fn a_dedented_literal_holds_its_dedented_text() {
    runs(
        r#"
def doc() -> str:
    return f"""{'''
        hello
          world
        '''}|{'''
        it's'
        '''}"""

assert doc() == "hello\n  world|it's'", doc()
print("ok")
"#,
    );
}

/// a forward reference in f-strings of both quotes, or holding a string of its own, has no quote
/// that can delimit it in the field, and is written as the code points of the string python
/// reads it as
#[test]
fn a_forward_reference_no_quote_can_hold_is_written_as_its_code_points() {
    runs(
        r#"
assert f"{f'{list[Later]()}'}" == "[]"
assert f"{list[Later | 'x']()}" == "[]"

class Later:
    pass

print("ok")
"#,
    );
}

/// a dedented f-string in a replacement field whose text ends in its own quote writes those
/// quotes in a replacement field of its own, since no backslash can escape them there
#[test]
fn a_dedented_f_string_ending_in_its_quote_holds_it() {
    runs(
        r#"
y = 1
def doc() -> str:
    return f"""{f'''
        x{y}{{''
        '''}"""

assert doc() == "x1{''", doc()
print("ok")
"#,
    );
}

/// a string tag in a replacement field writes the strings of the template it is handed there:
/// each literal part, each field's source text, its conversion and its format spec
#[test]
fn a_string_tag_writes_its_template_in_the_field() {
    runs(
        r#"
def told(template: object) -> str:
    return repr(getattr(template, "strings", None)) + repr(
        [(i.expression, i.conversion, i.format_spec) for i in getattr(template, "interpolations", ())]
    )

who = "w"
assert f'{told"hi"}' == "('hi',)[]", f'{told"hi"}'
assert f"{told'a{who!r:>5}b'}" == "('a', 'b')[('who', 'r', '>5')]", f"{told'a{who!r:>5}b'}"
print("ok")
"#,
    );
}
