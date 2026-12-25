//! runs bare calls of reified functions on a real interpreter, by each way a callee can be
//! reached. the wrapper refuses a call that is not given its type arguments, so a call the
//! lowering leaves as it is fails here

use std::process::Command;

use by_transforms::{Config, PythonVersion, transpile};

mod common;
mod interpreters;

const PROGRAM: &str = r#"
class Kind:
    def kind[T](self, data: list[T]) -> object:
        return T

    def forward[T](self, data: list[T]) -> list[T]:
        return Kept(data).data

    def __call__[T](self, data: list[T]) -> object:
        return ("called", T)

class Kept[T]:
    init(data: list[T]):
        self.data = data
        self.of = T

class Other:
    def kind[T](self, data: list[T]) -> object:
        return ("other", T)

class Plain:
    def kind(self, data: list[int]) -> object:
        return "plain"

    def __call__(self, data: list[int]) -> object:
        return "plain called"

class Holder:
    let k: Kind
    init(k: Kind):
        self.k = k

    def make(self) -> Kind:
        return self.k

# an instance
kind = Kind()
assert kind([1]) == ("called", int)
assert Kind()(["a"]) == ("called", str)
assert Holder(kind).k([1]) == ("called", int)
assert Holder(kind).make()([1]) == ("called", int)

# a union
def either(k: Kind | Other) -> object:
    return k.kind([1])

assert either(Kind()) == int
assert either(Other()) == ("other", int)

def maybe_plain(k: Kind | Plain) -> object:
    return k.kind([1])

assert maybe_plain(Kind()) == int
assert maybe_plain(Plain()) == "plain"

def called(k: Kind | Plain) -> object:
    return k([1])

assert called(Kind()) == ("called", int)
assert called(Plain()) == "plain called"

def left[T](data: list[T]) -> object:
    return ("left", T)

def right[T](data: list[T]) -> object:
    return ("right", T)

def function_or_instance(f: bool) -> object:
    return (left if f else kind)([1])

assert function_or_instance(True) == ("left", int)
assert function_or_instance(False) == ("called", int)

# an optional chain
def chained(h: Holder?) -> object:
    return h?.k.kind([1])

assert chained(Holder(kind)) == int
assert chained(None) is None

def chained_union(k: (Kind | Other)?) -> object:
    return k?.kind([1])

assert chained_union(Other()) == ("other", int)
assert chained_union(None) is None

def chained_instance(h: Holder?) -> object:
    return h?.k([1])

assert chained_instance(Holder(kind)) == ("called", int)
assert chained_instance(None) is None

# a function that only passes its type parameter on
def forwarded(k: Kind?) -> object:
    return k?.forward([1])

assert forwarded(kind) == [1]

# one arm was given its type arguments where it was written
def kind_of[T](data: list[T]) -> object:
    return ("kind", T)

def other_kind_of[T](data: list[T]) -> object:
    return ("other", T)

def given(first: bool) -> object:
    return (kind_of[int] if first else other_kind_of)([1])

assert given(True) == ("kind", int)
assert given(False) == ("other", int)

def chained_maybe_plain(k: (Kind | Plain)?) -> object:
    return k?.kind([1])

assert chained_maybe_plain(Kind()) == int
assert chained_maybe_plain(Plain()) == "plain"
assert chained_maybe_plain(None) is None

# parentheses around the callee, and a call further down the chain
def grouped(h: Holder?) -> object:
    return ((h?.k).forward)([1])

def later(h: Holder?) -> object:
    return h?.make().forward([1])

assert grouped(Holder(kind)) == [1]
assert later(Holder(kind)) == [1]
assert later(None) is None

# a method of a generic class, whose own type parameters are left
class Box[T]:
    init(value: T):
        self.value = value

    def beside[U](self, other: list[U]) -> object:
        return U

    def __call__[U](self, other: list[U]) -> object:
        return ("called", U)

assert Box("a").beside([1]) == int
assert Box("a")([1]) == ("called", int)

# a union argument picks the specialization of an instance's `__call__` too
class Shown:
    def __call__[T](self, t: T) -> tuple[T, T]:
        ran.append(T)
        return t, t

ran: list[object] = []

def shown(x: int | str):
    Shown()(x)

shown(int("1"))
shown(str(2))
assert ran == [int, str]

class Shows:
    def show[T](self, t: T) -> tuple[T, T]:
        ran.append(T)
        return t, t

def chained_show(s: Shows?, x: int | str):
    s?.show(x)

ran.clear()
chained_show(Shows(), str(2))
chained_show(Shows(), int("1"))
chained_show(None, int("1"))
assert ran == [str, int]

# a private type parameter, and one of the lowering's own, are read inside a class
class Private:
    def kind[__T](self, data: list[__T]) -> object:
        return __T

    static def made(data: list[int] | list[str]) -> bool:
        return data is list[int]

    def read(self, data: list[int] | list[str]) -> bool:
        return data is list[int]

    def passes_on(self, data: list[int] | list[str]) -> object:
        return left(data)

assert Private().kind([1]) == int
assert Private.made([1]) is True
assert Private.made(["a"]) is False
assert Private().read([1]) is True
assert Private().read(["a"]) is False
assert Private().passes_on(["a"]) == ("left", str)

# a block handed to a generic call whose result is checked
def run[T](data: list[T], block: () -> None) -> T:
    block()
    return data[0]

ran.clear()
first: int = run([1]):
    ran.append("block")
assert first == 1
assert ran == ["block"]

extension str:
    def each[T](self, data: list[T], block: (str) -> None) -> T:
        block(self)
        return data[0]

ran.clear()
second: int = "ab".each([2]):
    ran.append(it)
assert second == 2
assert ran == ["ab"]

# an extension method and one of the class's own, in one optional chain
extension Kind:
    def noted[T in (int, str)](self, t: T) -> Kind:
        ran.append(T)
        return self

def noted_between(k: Kind?, x: int | str) -> object:
    return k?.noted(x).kind([1])

def noted_last(h: Holder?, x: int | str) -> object:
    return h?.k.kind([1]), h?.make().noted(x)

ran.clear()
assert noted_between(kind, 1) == int
assert noted_between(kind, "a") == int
assert noted_between(None, 1) is None
assert noted_last(Holder(kind), "a")[0] == int
assert ran == [int, str, str]

def shows[T](t: T, block: () -> None) -> tuple[T, T]:
    ran.append(T)
    block()
    return t, t

def shown_with_block(x: int | str):
    shows(x):
        ran.append("block")

ran.clear()
shown_with_block(int("1"))
shown_with_block(str(2))
assert ran == [int, "block", str, "block"]

# an override that takes no type arguments, where the lowering made the base's
class Base:
    static def ints(data: list[int] | list[str]) -> bool:
        return data is list[int]

class Override(Base):
    override class def ints(cls, data: list[int] | list[str]) -> bool:
        return cls === Override

def ints(base: Base) -> bool:
    return base.ints([1])

assert ints(Base()) is True
assert ints(Override()) is True

# a converted argument leaves the others to choose the specialization
class Meters:
    init(value: int):
        self.value = value

    class def __from__(cls, value: int) -> Meters:
        return Meters(value)

class Cell[T]:
    init(value: T):
        self.value = value

    def of(self) -> object:
        return T

def scaled[T](by: Meters, cell: Cell[T]) -> object:
    return (by.value, T)

class Scale:
    def scaled[T](self, by: Meters, cell: Cell[T]) -> object:
        return (by.value, T)

def converted(cell: Cell[int] | Cell[str]) -> object:
    return (scaled(3, cell), Scale().scaled(4, cell))

def converted_union(small: bool, x: int | str) -> None:
    def show[T](by: Meters, t: T) -> tuple[T, T]:
        ran.append((by.value, T))
        return t, t
    show(3 if small else 4, x)

ran.clear()
converted_union(True, int("1"))
converted_union(False, str(2))
assert ran == [(3, int), (4, str)]

# and is converted in a call through a chain
def chained_scale(scale: Scale?) -> object:
    return scale?.scaled(5, Cell[int](1))

assert chained_scale(Scale()) == (5, int)

assert converted(Cell[int](1)) == ((3, int), (4, int))
assert converted(Cell[str]("a")) == ((3, str), (4, str))

print("ok")
"#;

#[test]
fn a_bare_call_is_given_its_type_arguments_however_it_is_reached() {
    let Some(python) = common::python(PythonVersion::PY312) else {
        return;
    };
    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    let lowered = transpile(PROGRAM, &config).expect("the program should transpile");
    let output = Command::new(&python.command)
        .args(["-c", &lowered])
        .output()
        .expect("python should run");
    assert!(
        output.status.success(),
        "{}\n--- lowered ---\n{lowered}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
}
