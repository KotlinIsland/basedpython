//! Runtime tests for class attributes typed as reading back the value they hold.
//!
//! Python makes a method of a function an instance reads off its class, and leaves other
//! callables alone. An attribute typed as a callable says neither, so what a read of it is called
//! with would depend on which of the two it held. Each program runs with both.

use std::process::Command;

use by_transforms::{Config, PythonVersion, transpile};

mod common;
mod interpreters;

const PRELUDE: &str = r#"
import functools

def plain(x: object) -> str:
    return f"plain {x}"

class Instance:
    def __call__(self, x: object) -> str:
        return f"instance {x}"

class Memo:
    def __init__(self, function: (object) -> str):
        self.function = function
    def __call__(self, x: object) -> str:
        return self.function(x)
    def __get__(self, instance: object, owner: object = None) -> () -> str:
        return lambda: "bound"

def pick(kind: str) -> (object) -> str:
    if kind == "function":
        return plain
    if kind == "cache":
        return functools.lru_cache(plain)
    if kind == "partial":
        return functools.partial(plain)
    if kind == "descriptor":
        return object.__repr__
    if kind == "decorated":
        return Memo(plain)
    return Instance()

kinds = ["function", "cache", "partial", "descriptor", "decorated", "instance"]
"#;

fn run(name: &str, body: &str) {
    let source = format!("{PRELUDE}{body}\nprint(\"ok\")\n");
    for interpreter in interpreters::interpreters() {
        let target = interpreter.version.min(PythonVersion::PY314);
        let config = Config {
            min_version: target,
            ..Config::default()
        };
        let transpiled = transpile(&source, &config).expect("transpile should succeed");
        let output = common::run_source(
            Command::new(&interpreter.command).args(["-W", "error"]),
            &transpiled,
        );
        assert!(
            output.status.success(),
            "{name} failed on {interpreter}:\n{}\n--- transpiled ---\n{transpiled}",
            String::from_utf8_lossy(&output.stderr),
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
        interpreters::ran(&interpreter, target);
    }
}

#[test]
fn a_class_body_binding() {
    run(
        "a class body binding",
        r#"
for kind in kinds:
    value = pick(kind)
    class A:
        inferred = pick(kind)
        declared: (object) -> str = pick(kind)
        (unpacked, _other) = (pick(kind), 1)
        for looped in [pick(kind)]:
            pass
        if kind != "never":
            conditional = pick(kind)
        # the body reads the value itself
        inside = inferred(1)
        private hidden = pick(kind)
        def read_hidden(self) -> str:
            return self.hidden(1)
    assert A().inferred(1) == value(1), kind
    assert A.inferred(1) == value(1), kind
    assert A().declared(1) == value(1), kind
    assert A().unpacked(1) == value(1), kind
    assert A().looped(1) == value(1), kind
    assert A().conditional(1) == value(1), kind
    assert A.inside == value(1), kind
    assert A().read_hidden() == value(1), kind
"#,
    );
}

#[test]
fn a_name_the_body_does_not_reach_stays_unbound() {
    run(
        "an unreached binding",
        r#"
conditional = 1
class A:
    if len(kinds) == 0:
        conditional = pick("function")
        private hidden = pick("function")

assert not hasattr(A, "conditional")
"#,
    );
}

#[test]
fn a_write_to_a_class() {
    run(
        "a write to a class",
        r#"
class A:
    a: (object) -> str = plain
    b: (object) -> str = plain

    @classmethod
    def set(cls, value: (object) -> str):
        cls.a = value

for kind in kinds:
    value = pick(kind)
    A.a = value
    assert A().a(1) == value(1), kind
    A.set(value)
    assert A().a(1) == value(1), kind
    kept = A.b = value
    assert kept === value
    assert A().b(1) == value(1), kind
    A.a, A.b = plain, value
    assert A().a(1) == plain(1), kind
    assert A().b(1) == value(1), kind
    for A.a in [value]:
        pass
    assert A().a(1) == value(1), kind
"#,
    );
}

#[test]
fn a_method_still_binds() {
    run(
        "a method",
        r#"
from dataclasses import dataclass

def free(self: object) -> str:
    return type(self).__name__

class A:
    def method(self) -> str:
        return type(self).__name__
    alias = method
    borrowed = free
    @property
    def prop(self) -> str:
        return type(self).__name__
    @staticmethod
    def static(x: int) -> int:
        return x

assert A().method() == "A"
assert A().alias() == "A"
assert A().borrowed() == "A"
assert A().prop == "A"
assert A().static(1) == 1

@dataclass
class D:
    callback: (object) -> str = plain

assert D().callback === plain
assert D().callback(1) == "plain 1"
"#,
    );
}

#[test]
fn a_dunder_is_read_as_its_type_says() {
    run(
        "a dunder",
        r#"
def make() -> (object) -> str:
    return plain

class A:
    __call__ = make()

assert A()(1) == "plain 1"
"#,
    );
}

#[test]
fn a_type_parameter_may_be_a_callable() {
    run(
        "a type parameter",
        r#"
def holding[T](value: T) -> T:
    class Holder:
        held = value
    return Holder().held

for kind in kinds:
    value = pick(kind)
    assert holding(value) === value, kind
assert holding(1) == 1
"#,
    );
}

#[test]
fn a_body_that_never_binds_the_name() {
    run(
        "a binding for the checker alone",
        r#"
from typing import TYPE_CHECKING

class A:
    if TYPE_CHECKING:
        a: (object) -> str = plain
    n = 1

assert A.n == 1
assert not hasattr(A, "a")
"#,
    );
}

#[test]
fn a_member_of_an_enum() {
    run(
        "an enum",
        r#"
from enum import Enum

class E(Enum):
    One = 1
    size = len
    member: (object) -> str = Instance()
    function: (object) -> str = plain

assert [each.name for each in E] == ["One", "size", "member"]
assert E.One.function(1) == "plain 1"
"#,
    );
}

#[test]
fn a_dataclass_whose_instance_reads_the_class() {
    run(
        "a dataclass",
        r#"
import sys
from dataclasses import dataclass, field

@dataclass
class Own:
    a: (object) -> str = plain
    def __init__(self):
        pass

@dataclass
class Left:
    a: (object) -> str = field(default=plain, init=False)
    b: (object) -> str = plain

class Sub(Left):
    def __init__(self):
        pass

assert Own().a(1) == "plain 1"
assert Left().a(1) == "plain 1"
assert Left().b === plain
assert Left(Instance()).b(1) == "instance 1"
assert Sub().a(1) == Sub().b(1) == "plain 1"

if sys.version_info >= (3, 10):
    @dataclass(slots=True)
    class Slotted:
        a: (object) -> str = plain

    assert Slotted().a(1) == "plain 1"
    assert Slotted(Instance()).a(1) == "instance 1"
"#,
    );
}

#[test]
fn a_named_tuple_keeps_its_fields() {
    run(
        "a named tuple",
        r#"
from typing import NamedTuple

class N(NamedTuple):
    a: (object) -> str = plain

assert N().a(1) == "plain 1"
assert N(Instance()).a(1) == "instance 1"
"#,
    );
}

#[test]
fn a_write_to_a_name_the_metaclass_has() {
    run(
        "a write past the metaclass",
        r#"
class Meta(type):
    a: int = 1
    @property
    def held(cls) -> (object) -> str:
        return plain
    @held.setter
    def held(cls, value: (object) -> str):
        global given
        given = value

given: object = None

class A(metaclass=Meta):
    __call__: (object) -> str = Instance()
    a: (object) -> str = Instance()
    held: (object) -> str = Instance()

A.__call__ = plain
A.a = plain
A.held = plain
assert A()(1) == "plain 1"
assert A().a(1) == "plain 1"
assert given === plain
"#,
    );
}

#[test]
fn a_static_property_that_answers_a_callable() {
    run(
        "a static property",
        r#"
class A:
    a: (object) -> str = plain
    static let q: (object) -> str
        get() = plain

assert A().a(1) == "plain 1"
assert A.q(1) == "plain 1"
assert A().q(1) == "plain 1"
"#,
    );
}

#[test]
fn a_name_python_makes_a_classmethod_of() {
    run(
        "a class's own hooks",
        r#"
class Item:
    __class_getitem__: (object) -> str = plain

class Base:
    __init_subclass__: () -> None = lambda: seen.append("made")

seen: list[str] = []

class Sub(Base): ...

assert Item[1] == "plain 1"
assert seen == ["made"]
"#,
    );
}

#[test]
fn an_override_of_a_method_stays_one() {
    run(
        "an override of a method",
        r#"
import json

def describe() -> (object) -> str:
    return lambda x: type(x).__name__

def encode() -> (json.JSONEncoder, object) -> object:
    return lambda encoder, value: "encoded"

class Button:
    def press(self) -> str:
        return "pressed"
    def __neg__(self) -> str:
        return "negated"
    on_click: (object) -> str = plain

class Labelled(Button):
    press = describe()
    __neg__ = describe()
    on_click = describe()

class Fixed(Button):
    let press = describe()

class Mixin:
    press = describe()

class Mixed(Mixin, Button): ...

class Encoder(json.JSONEncoder):
    default = encode()

def use(button: Button):
    assert button.press() == "Labelled"
    assert -button == "Labelled"
    assert button.on_click(1) == "int"

use(Labelled())
assert Fixed().press() == "Fixed"
assert Mixed().press(1) == "int"
assert json.dumps(Instance(), cls=Encoder) == '"encoded"'
"#,
    );
}

#[test]
fn a_write_to_a_specialized_class() {
    run(
        "a write to a specialized class",
        r#"
class Box[T]:
    a: (object) -> str = Instance()

Box[int].a = plain
assert Box[int]().a(1) == "plain 1"
"#,
    );
}
