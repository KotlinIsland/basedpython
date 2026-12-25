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
    run_program(name, &format!("{PRELUDE}{body}"));
}

fn run_program(name: &str, program: &str) {
    let source = format!("{program}\nprint(\"ok\")\n");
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

const DECORATORS: &str = r#"
from typing import Any

class Counting:
    """counts what it is called with, and does not bind"""
    def __call__(self, *args: object) -> str:
        return ", ".join(type(arg).__name__ if not isinstance(arg, type) else f"type[{arg.__name__}]" for arg in args)

def returned(kind: str) -> (object) -> str:
    counting = Counting()
    if kind == "function":
        return lambda x: counting(x)
    if kind == "cache":
        return functools.lru_cache(counting)
    if kind == "partial":
        return functools.partial(counting)
    if kind == "method":
        return counting.__call__
    return counting

def deco(kind: str) -> (object) -> (object) -> str:
    return lambda function: returned(kind)
"#;

#[test]
fn a_decorated_method_binds_whatever_its_decorator_returned() {
    run(
        "a decorated method",
        &format!(
            "{DECORATORS}{}",
            r#"
def check(kind: str):
    @deco(kind)
    def free(x: object) -> str: return ""

    class Base:
        def replaced(self) -> str:
            return "base"
        def __neg__(self) -> str:
            return "base"

    class A(Base):
        @deco(kind)
        def method(self) -> str: return ""
        alias = free
        replaced = returned(kind)
        @deco(kind)
        def __pos__(self) -> str: return ""
        __neg__ = returned(kind)
        @deco(kind)
        @classmethod
        def on_class(cls) -> str: return ""
        @deco(kind)
        @staticmethod
        def static(x: object) -> str: return ""
        @staticmethod
        @deco(kind)
        def wrapped_static(x: object) -> str: return ""
        @classmethod
        @deco(kind)
        def wrapped_class(cls) -> str: return ""

    class B(A): ...

    a = A()
    assert a.method() == "A", kind
    assert A.method(1) == "int", kind
    assert a.alias() == "A", kind
    assert a.replaced() == "A", kind
    assert +a == "A", kind
    assert -a == "A", kind
    assert a.on_class() == "type[A]", kind
    assert A.on_class() == "type[A]", kind
    assert B().on_class() == "type[B]", kind
    assert B().method() == "B", kind
    assert a.static(1) == "int", kind
    assert A.static(1) == "int", kind
    assert a.wrapped_static(1) == "int", kind
    assert a.wrapped_class() == "type[A]", kind

for kind in ["function", "cache", "partial", "method", "object"]:
    check(kind)
"#
        ),
    );
}

#[test]
fn a_decorated_abstract_method_stays_abstract() {
    run(
        "a decorated abstract method",
        &format!(
            "{DECORATORS}{}",
            r#"
from abc import ABC, abstractmethod

class Shape(ABC):
    @abstractmethod
    @deco("object")
    def area(self) -> str: return ""

class Square(Shape):
    @deco("object")
    def area(self) -> str: return ""

shape: Any = Shape
try:
    shape()
except TypeError:
    pass
else:
    assert False
assert Square().area() == "Square"
"#
        ),
    );
}

#[test]
fn a_value_that_binds_itself_is_left_to() {
    run(
        "a decorator with a `__get__`",
        &format!(
            "{DECORATORS}{}",
            r#"
class Traced:
    """binds what it wraps, as `wrapt` does"""
    def __init__(self, function: Any):
        self.function = function
    def __get__(self, instance: Any, owner: Any = None) -> Any:
        return Traced(self.function.__get__(instance, owner))
    def __call__(self, *args: Any) -> str:
        return "traced " + self.function(*args)

def traced(function: Any) -> (object) -> str:
    return Traced(function)

class A:
    @traced
    def method(self) -> str:
        return type(self).__name__
    @traced
    @classmethod
    def on_class(cls) -> str:
        return cls.__name__

class B(A): ...

assert A().method() == "traced A"
assert B().method() == "traced B"
assert A.on_class() == "traced A"
assert B().on_class() == "traced B"
"#
        ),
    );
}

#[test]
fn a_class_holds_what_can_be_told_apart_from_no_wrapper() {
    run(
        "reads of the class's `__dict__`",
        &format!(
            "{DECORATORS}{}",
            r#"
import inspect

def tagged(kind: str) -> (Any) -> (object) -> str:
    def decorate(function: Any) -> (object) -> str:
        value: Any = returned(kind)
        value.route = "/"
        functools.update_wrapper(value, function)
        return value
    return decorate

class A:
    @tagged("cache")
    def cached(self) -> str:
        """cached doc"""
        return ""
    @tagged("object")
    def counted(self) -> str:
        """counted doc"""
        return ""
    @classmethod
    @tagged("object")
    def on_class(cls) -> str:
        return ""

held: Any = vars(A)
for name in ["cached", "counted"]:
    value = held[name]
    assert callable(value), name
    assert value.route == "/", name
    assert value.__name__ == name, name
    assert value.__doc__ == f"{name} doc", name
    assert id(inspect.unwrap(value)) == id(value.__wrapped__), name
    assert value(1) == "int", name
assert isinstance(held["counted"], Counting)
assert A().counted() == "A"
assert isinstance(held["on_class"], classmethod)
assert A.on_class() == "type[A]"
"#
        ),
    );
}

#[test]
fn a_method_defined_in_one_branch_binds() {
    run(
        "a method defined under a condition",
        &format!(
            "{DECORATORS}{}",
            r#"
def check(kind: str, decorated: bool):
    class A:
        if decorated:
            @deco(kind)
            def method(self) -> str: return ""
            @deco(kind)
            @classmethod
            def on_class(cls) -> str: return ""
        else:
            def method(self) -> str: return "plain"
            @classmethod
            def on_class(cls) -> str: return "plain"

    assert A().method() == ("A" if decorated else "plain"), kind
    assert A.on_class() == ("type[A]" if decorated else "plain"), kind

for kind in ["function", "cache", "partial", "method", "object"]:
    check(kind, True)
    check(kind, False)
"#
        ),
    );
}

#[test]
fn a_method_written_to_a_class_binds() {
    run(
        "a write of a decorated method",
        &format!(
            "{DECORATORS}{}",
            r#"
def check(kind: str):
    class A:
        @deco(kind)
        def method(self) -> str: return ""

    class B:
        method = A.method

    class C(A): ...

    assert B().method() == "B", kind
    B.method = A.method
    assert B().method() == "B", kind
    C.method = B.method
    assert C().method() == "C", kind
    written: type[B] = B
    written.method = A.method
    assert B().method() == "B", kind

for kind in ["function", "cache", "partial", "method", "object"]:
    check(kind)
"#
        ),
    );
}

#[test]
fn a_decorated_method_of_an_extension_takes_the_value() {
    run_program(
        "a decorated method of an extension",
        r#"
from collections.abc import Generator
from contextlib import contextmanager

extension str:
    @contextmanager
    def opened(self) -> Generator[int]:
        yield len(self)

with "abc".opened() as size:
    assert size == 3
"#,
    );
}

#[test]
fn a_value_written_over_a_method_is_left_to_python() {
    run(
        "a write over a decorated method",
        &format!(
            "{DECORATORS}{}",
            r#"
from collections.abc import Callable
from unittest.mock import Mock

class A:
    @deco("object")
    def method(self) -> str: return ""
    @deco("object")
    @classmethod
    def on_class(cls) -> str: return ""

def own(function: object) -> Callable[dynamic, str]:
    return Counting().__call__

class Loose:
    @own
    def method(self) -> str: return ""

assert Loose().method() == ""

mock: Any = Mock(return_value="mocked")
A.method = mock
assert A().method() == "mocked"
mock.assert_called_once_with()
A.method = Mock(return_value="typed")
assert A().method() == "typed"

class Fake:
    def method(self) -> str: return "fake"

class Replaced(Loose): ...

Replaced.method = Fake().method
assert Replaced().method() == "fake"
Replaced.method = staticmethod(lambda: "static")
assert Replaced().method() == "static"
"#
        ),
    );
}

#[test]
fn a_write_to_either_of_two_classes_keeps_an_attribute_unbound() {
    run(
        "a write to a union of classes",
        &format!(
            "{DECORATORS}{}",
            r#"
class A:
    callback: (Any) -> str = plain
class B:
    @deco("function")
    def callback(self) -> str: return ""

def written(value: Any) -> str:
    return f"written {type(value).__name__}"

for kind in (A, B):
    kind.callback = written
assert A().callback("s") == "written str"
"#
        ),
    );
}

#[test]
fn a_held_method_takes_writes_and_equality() {
    run(
        "a method found in the class's `__dict__`",
        &format!(
            "{DECORATORS}{}",
            r#"
class A:
    @deco("object")
    def method(self) -> str: return ""

held: Any = vars(A)["method"]
held.calls = 5
method: Any = A.method
assert method.calls == 5
assert held == method
assert method == held
assert hash(held) == hash(method)
del held.calls
assert not hasattr(method, "calls")
"#
        ),
    );
}

#[test]
fn a_member_python_makes_of_an_enum_stays_one() {
    run(
        "a decorated method of an enum",
        &format!(
            "{DECORATORS}{}",
            r#"
from enum import Enum

class E(Enum):
    X = 1
    @deco("object")
    def method(self) -> str: return ""

members: Any = list(E)
assert len(members) == 2
assert E.__dict__["method"] is not None
held: Any = E
assert isinstance(held.method, Enum)
"#
        ),
    );
}
