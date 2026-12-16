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

use std::process::Command;

use by_transforms::{Config, PythonVersion, transpile};

mod common;
mod interpreters;

/// basedpython whose module-level `assert`s exercise the promotion end to end
const PROGRAM: &str = r#"
# reads a value as python sees it. the checker folds `repr(x)` of a wrapped optional to the
# type's own name, which would make the asserts below look always false to it and leave the
# rest of the program unreachable, unconverted
def shown(x: object) -> str:
    return repr(x)

class Box[Element]:
    private value: Element? = None

    def set(self, value: Element) -> None:
        self.value = value

    def get(self) -> Element?:
        return self.value

# an attribute assignment, and a present `None` kept apart from the absent case
b = Box[int?]()
assert shown(b.get()) == "None", shown(b.get())
b.set(None)
assert shown(b.get()) == "Some(None)", shown(b.get())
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

assert [shown(x) for x in listed(1)] == ["Some(1)", "None"], listed(1)

# a nested optional's present case
y: int?? = 5
assert y! == 5

# a value that is already wrapped, or absent, is not wrapped again
assert shown(take(Some(1))) == "Some(1)", shown(take(Some(1)))
assert shown(take(None)) == "None", shown(take(None))

# a reified callee is given the type argument solved from the present case
def kind[T](t: T?) -> str:
    return shown(T)

assert kind(1) == kind(Some(1)), (kind(1), kind(Some(1)))
assert kind(t=1) == kind(Some(1)), kind(t=1)

# equality follows what is wrapped
zs: list[int??] = [1, 2]
assert zs.count(1) == 1, zs
zs.remove(1)
assert [shown(z) for z in zs] == ["Some(2)"], zs
assert len({Some(1), Some(1)}) == 1

# an assignment through `global`
g: int?? = None

def set_global() -> None:
    global g
    g = 4

set_global()
assert shown(g) == "Some(4)", shown(g)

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
assert o.v + 1 == 2, shown(o.v)

print("ok")
"#;

#[test]
fn promoted_values_run_correctly() {
    let Some(python) = common::python(PythonVersion::PY39) else {
        return;
    };
    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    let transpiled = transpile(PROGRAM, &config).expect("transpile should succeed");
    // a section the checker took to be unreachable would be left unconverted and could still
    // pass, `!` of a bare value being the value: the last sites have to be converted
    for converted in [
        "kind[_by_lit(1)](Optional(1))",
        "g = Optional(4)",
        "o.p = 1",
    ] {
        assert!(
            transpiled.contains(converted),
            "expected `{converted}` in:\n{transpiled}"
        );
    }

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
