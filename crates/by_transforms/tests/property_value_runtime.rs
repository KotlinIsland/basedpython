//! Runtime test for the initial value of a property with an accessor block.
//!
//! The unit tests compare the python a property lowers to, which reads as right while the
//! value finds another name than the one the checker resolved, or while a constructor the
//! class inherits never runs. So this runs the lowered python, for each shape a constructor
//! comes in.
//!
//! No third-party packages are needed, so the program is transpiled for whichever
//! interpreter runs it; if none is found the test skips, and says so, rather than fails.

use std::process::Command;

use by_transforms::{Config, PythonVersion, transpile};

mod common;
mod interpreters;

/// each instance gets a value of its own, whatever its constructor looks like
const PER_INSTANCE: &str = r#"
from typing import overload

class NoConstructor:
    var x: list[int] = []
        get() = field

class Bodyless:
    init(let n: int)
    var x: list[int] = []
        get() = field

class OneLine:
    def __init__(self, n: int): self.n = n
    var x: list[int] = []
        get() = field

class Documented:
    def __init__(self, n: int):
        """the docstring"""
        self.n = n
    var x: list[int] = []
        get() = field

class Overloaded:
    @overload
    def __init__(self, n: int): ...
    @overload
    def __init__(self, n: str): ...
    def __init__(self, n: object):
        self.n = n
    var x: list[int] = []
        get() = field

class Box[T]: ...

class Labelled:
    K = 7
    init(let n: int)
    var z: (K: int, n: int) = (K=K, n=2)
        get() = field
    var x: (a: int, b: list[int]) = (a=1, b=[])
        get() = field
    var y: object = Box[T=int]
        get() = field

one, other = Labelled(1), Labelled(2)
one.x.b.append(1)
assert (one.x.b, other.x.b, one.x.a, one.n) == ([1], [], 1, 1)
assert str(one.y) == str(Box[int])
assert (one.z.K, one.z.n) == (7, 2)

NoConstructor().x.append(1)
assert NoConstructor().x == []

for made in (Bodyless, OneLine, Documented, Overloaded):
    first, second = made(1), made(2)
    first.x.append(1)
    assert (first.n, second.n) == (1, 2), made
    assert (first.x, second.x) == ([1], []), made

assert Documented.__init__.__doc__ == "the docstring"

print("ok")
"#;

/// a value reads what the class body reads, not what the constructor binds
const NAMES: &str = r#"
import json
from typing import Any

n = 5

class ReadsAMember:
    LIMIT = 10
    init(let n: int)
    var x: list[int] = [LIMIT]
        get() = field

class ReadsAMemberWithoutAConstructor:
    LIMIT = 10
    var x: int = (
        LIMIT
        + 1
    )
        get() = field

class ParameterOfTheSameName:
    init(let n: int)
    var x: int = n
        get() = field

class LocalOfTheSameName:
    def __init__(self):
        n = 3
        self.local = n
    var x: int = n
        get() = field

class ModuleOfTheSameName:
    def __init__(self, json: str):
        self.j = json
    var x: str = json.dumps([1])
        get() = field

class ReadsACheckedMember:
    ITEMS = [1, 2]
    private let hidden: int = 7
    LOADED: Any = json.loads("3")
    init(let n: int)
    var x: list[int] = [i for i in ITEMS]
        get() = field
    var y: int = LOADED + hidden
        get() = field

class ComprehensionOfTheSameName:
    LIMIT = 3
    init(let n: int)
    var x: list[int] = [LIMIT for LIMIT in range(LIMIT)]
        get() = field

class PropertyOfTheFunctionsName:
    LIMIT = 10
    var x_initial: int = 3
        get() = field
    init(let n: int)
    var x: int = LIMIT
        get() = field

class LambdaThatBinds:
    init(let j: int)
    var x: () -> int = lambda: (j := 3) + j
        get() = field

class OtherReceiver:
    def __init__(this): ...
    var x: int = 1
        get() = field

class NoReceiver:
    def __init__(*args: object): ...
    var x: int = 1
        get() = field

class ReadsALaterClass:
    init(let n: int)
    var x: object = Later()
        get() = field

class Later: ...

assert (ReadsAMember(3).n, ReadsAMember(3).x) == (3, [10])
assert ReadsAMember(3).x !== ReadsAMember(3).x
assert ReadsAMemberWithoutAConstructor().x == 11
assert (ParameterOfTheSameName(3).n, ParameterOfTheSameName(3).x) == (3, 5)
assert (LocalOfTheSameName().local, LocalOfTheSameName().x) == (3, 5)
assert (ModuleOfTheSameName("j").j, ModuleOfTheSameName("j").x) == ("j", "[1]")
assert (ReadsACheckedMember(1).x, ReadsACheckedMember(1).y) == ([1, 2], 10)
assert (PropertyOfTheFunctionsName(1).x, PropertyOfTheFunctionsName(1).x_initial) == (10, 3)
assert ComprehensionOfTheSameName(1).x == [0, 1, 2]
assert LambdaThatBinds(1).x() == 6
assert OtherReceiver().x == 1
assert NoReceiver().x == 1
assert isinstance(ReadsALaterClass(1).x, Later)

print("ok")
"#;

/// a class without a constructor of its own still runs the one it stands in for
const INHERITED: &str = r#"
class Base:
    init(let n: int)

class OfInit(Base):
    var x: int = 1
        get() = field

class OfInt(int):
    var x: int = 1
        get() = field

class Property:
    var x: int = 1
        get() = field

class OfProperty(Property):
    var y: int = 2
        get() = field

class OfPropertyOfInt(OfInt):
    var y: int = 2
        get() = field

class OwnNew:
    def __new__(cls, n: int):
        made = super().__new__(cls)
        made.n = n
        return made
    var x: int = 1
        get() = field

class OfError(ValueError):
    var x: int = 1
        get() = field

assert (OfInit(3).n, OfInit(n=3).x) == (3, 1)
assert (OfInt("7") + 0, OfInt(7).x) == (7, 1)
assert (OfProperty().x, OfProperty().y) == (1, 2)
assert (OfPropertyOfInt(7) + 0, OfPropertyOfInt(7).x, OfPropertyOfInt(7).y) == (7, 1, 2)
assert (OwnNew(3).n, OwnNew(3).x) == (3, 1)
assert (str(OfError("boom")), OfError("boom").x) == ("boom", 1)

try:
    OfProperty(1)
except TypeError:
    pass
else:
    raise AssertionError("an argument nothing takes is still refused")

print("ok")
"#;

fn run(program: &str) {
    let Some(python) = common::python(PythonVersion::PY39) else {
        return;
    };
    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    let transpiled = transpile(program, &config).expect("transpile should succeed");
    let output = Command::new(&python.command)
        .arg("-c")
        .arg(&transpiled)
        .output()
        .expect("failed to spawn python");

    assert!(
        output.status.success(),
        "transpiled program failed on {python}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
}

#[test]
fn each_instance_gets_its_own_value() {
    run(PER_INSTANCE);
}

#[test]
fn a_value_reads_the_names_the_class_body_reads() {
    run(NAMES);
}

#[test]
fn the_constructor_a_class_inherits_still_runs() {
    run(INHERITED);
}
