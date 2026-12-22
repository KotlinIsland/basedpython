//! Runtime test for the `Some(…)` a value gets at a site that declared a wrapped optional.
//!
//! The mdtest shows which sites the checker accepts; what it cannot show is that the
//! value stored there is the present case at runtime. Every claim exercised here is one
//! a plausible-looking lowering would break:
//!
//! - every conversion site wraps: a `return`, an annotated, plain and attribute
//!   assignment, a positional and a keyword argument, and each element of a display
//! - a present `None` stays apart from the absent case, which is the whole reason the
//!   wrapper exists: `!` reads it back as `None` rather than failing on absence
//! - a value that is already wrapped, or is the absent `None`, is left alone rather than
//!   wrapped a second time
//! - a type argument solved from the value promoted reaches a reified callee, which would
//!   otherwise refuse the call for a missing type argument
//! - present values compare by what they wrap, so a promoted argument finds the value a
//!   promoted element stored
//! - an assignment through `global` is promoted where the module declared the name, and an
//!   assignment through a property is checked against its setter, not its getter
//! - `is None` tells the absent case from a present `None`, which a checker that took the
//!   wrapper to overlap nothing would lower to `False`, and `??` falls back only on the absent
//!   case, giving what the present case holds
//! - `!` reads the wrapper only where the checker typed its operand a wrapped optional, so a
//!   generic `T | None` holding a wrapper as its `T` hands the wrapper back as typed

use std::process::Command;

use by_transforms::{Config, PythonVersion, transpile};

mod common;
mod interpreters;

/// basedpython whose module-level `assert`s exercise the promotion end to end
const PROGRAM: &str = r#"
class Box[Element]:
    private value: Element? = None

    def set(self, value: Element) -> None:
        self.value = value

    def get(self) -> Element?:
        return self.value

# an attribute assignment, and a present `None` kept apart from the absent case
b = Box[int?]()
assert repr(b.get()) == "None", repr(b.get())
b.set(None)
assert repr(b.get()) == "Some(None)", repr(b.get())
assert b.get()! is None
b.set(3)
assert b.get()! == 3

# a `return`
def present[T](t: T) -> T?:
    return t

assert present(1)! == 1
assert present(None)! is None

# an annotated and a plain assignment
def stored[T](t: T) -> T?:
    x: T? = t
    return x

def reassigned[T](t: T) -> T?:
    x: T? = None
    x = t
    return x

assert stored("a")! == "a"
assert reassigned(2.5)! == 2.5

# a positional and a keyword argument, to a generic parameter
def take[T](t: T?) -> T?:
    return t

def forward[U](u: U) -> U?:
    return take(u)

assert take(1)! == 1
assert take(t=2)! == 2
assert forward(3)! == 3

# each element of a display
def listed[T](t: T) -> list[T?]:
    xs: list[T?] = [t, None]
    return xs

assert [repr(x) for x in listed(1)] == ["Some(1)", "None"], listed(1)

# a nested optional's present case
y: int?? = 5
assert y! == 5

# a value that is already wrapped, or absent, is not wrapped again
assert repr(take(Some(1))) == "Some(1)", repr(take(Some(1)))
assert repr(take(None)) == "None", repr(take(None))

# equality follows what is wrapped
zs: list[int??] = [1, 2]
assert zs.count(1) == 1, zs
zs.remove(1)
assert [repr(z) for z in zs] == ["Some(2)"], zs
assert len({Some(1), Some(1)}) == 1

# an assignment through `global`
g: int?? = None

def set_global() -> None:
    global g
    g = 4

set_global()
assert repr(g) == "Some(4)", repr(g)

# `is None` tells the absent case from the present one, whatever it holds
def state(x: int??) -> str:
    if x is None:
        return "absent"
    return "present"

assert [state(None), state(Some(None)), state(1)] == ["absent", "present", "present"]

# `??` falls back on the absent case alone, and gives what the present case holds
ws: list[int??] = [None, Some(None), 2]
assert [w ?? -1 for w in ws] == [-1, None, 2], ws

# `!` over a `T | None` hands back the `T` it holds, a wrapper included
def unwrap_or_raise[T](x: T | None) -> T:
    return x!

r = unwrap_or_raise(Some(5))
assert (r ?? 0) == 5, repr(r)
assert repr(unwrap_or_raise(Some(None))) == "Some(None)"

# a property's setter takes what it declares, whatever its getter returns
class P:
    v: int = 0

    @property
    def p(self) -> int??:
        return Some(self.v)

    @p.setter
    def p(self, v: int) -> None:
        self.v = v

o = P()
o.p = 1
assert o.v + 1 == 2, repr(o.v)

print("ok")
"#;

/// the one site that needs python 3.12, which a function that reads its type parameter does
const REIFIED: &str = r#"
# a reified callee is given the type argument solved from the present case
def kind[T](t: T?) -> str:
    return repr(T)

assert kind(1) == kind(Some(1)), (kind(1), kind(Some(1)))
assert kind(t=1) == kind(Some(1)), kind(t=1)

print("ok")
"#;

#[test]
fn promoted_values_run_correctly() {
    runs_correctly(
        PROGRAM,
        PythonVersion::PY39,
        &[
            "g = Optional(4)",
            "o.p = 1",
            "w.value if w is not None else -1",
        ],
    );
}

#[test]
fn a_promoted_value_solves_a_reified_type_argument() {
    runs_correctly(
        REIFIED,
        PythonVersion::PY312,
        &["kind[_by_lit(1)](Optional(1))"],
    );
}

/// transpile `program` for the interpreter it then runs on, `at_least` or later, with each of
/// `conversions` in the output
fn runs_correctly(program: &str, at_least: PythonVersion, conversions: &[&str]) {
    let Some(python) = common::python(at_least) else {
        return;
    };
    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    let transpiled = transpile(program, &config).expect("transpile should succeed");
    // a section the checker took to be unreachable would be left unconverted and could still
    // pass, `!` of a bare value being the value: the last sites have to be converted
    for converted in conversions {
        assert!(
            transpiled.contains(converted),
            "expected `{converted}` in:\n{transpiled}"
        );
    }
    assert!(
        !transpiled.contains("if False"),
        "`x is None` folded to a constant in:\n{transpiled}"
    );

    let output = Command::new(&python.command)
        .arg("-c")
        .arg(&transpiled)
        .output()
        .expect("failed to spawn python");

    assert!(
        output.status.success(),
        "transpiled present-case program failed on {python}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}
