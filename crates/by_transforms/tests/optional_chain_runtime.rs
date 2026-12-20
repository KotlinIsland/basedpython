//! runtime test for the `?.` (optional chain) lowering, and the `?!` links of the same chains
//!
//! `a?.b` lowers to a conditional expression that evaluates each receiver once,
//! binding a compound one to a temporary, and stops at the first `None`. the
//! transform's unit tests assert on the lowered *text*; this test runs it, with the
//! chain written where the lowering has to compose with what surrounds it: behind a
//! call on another chain, whose receiver it passes through as source, and where python
//! refuses the `:=` that binds the temporary — a comprehension's iterable, and any
//! part of a comprehension in a class body
//!
//! no third-party packages are needed, so the program is transpiled for whichever interpreter
//! runs it; if none is found the test skips, and says so, rather than fails

use std::process::Command;

use by_transforms::{Config, PythonVersion, transpile};

mod common;
mod interpreters;
use common::python;

const CHAINS: &str = r#"
calls: list[str] = []

class Node:
    def __init__(self, value: int, items: list[int]):
        self.value = value
        self.items = items

    def me(self) -> Node?:
        calls.append("me")
        return self

    def nothing(self) -> Node?:
        return None

def make(present: bool) -> Node?:
    calls.append("make")
    return Node(1, [1, 2]) if present else None

# a chain behind a call on another chain
def through_a_call(n: Node?) -> int?:
    return n?.me()?.value

assert through_a_call(Node(3, [])) == 3 and through_a_call(None) is None
assert make(True)?.nothing()?.value is None

# in a comprehension's iterable
def iterable(present: bool) -> list[int]:
    return [x for x in make(present)?.items ?? []]

calls.clear()
assert iterable(True) == [1, 2] and calls == ["make"], "the receiver is evaluated once"
assert iterable(False) == []

def nested_iterable() -> list[int]:
    return [x for _ in [0] for x in make(True)?.me()?.items ?? []]

calls.clear()
assert nested_iterable() == [1, 2] and calls == ["make", "me"]

def in_a_display() -> list[list[int]?]:
    return [y for y in [make(True)?.items, make(False)?.items]]

assert in_a_display() == [[1, 2], None]

class Holder:
    let element: list[int?] = [make(present)?.value for present in [True, False]]
    let condition: list[int] = [k for k in [1, 2] if make(k == 1)?.value]

assert Holder.element == [1, None]
assert Holder.condition == [1]

# from a class body comprehension's first iterable, the chain's call still reads a
# builtin and an enclosing function's local, which the comprehension it moves into sees
class Picker:
    def __init__(self, items: list[int]):
        self.items = items

    def pick(self, f: (list[int]) -> int) -> list[int]:
        return [f(self.items)]

def picker() -> Picker?:
    return Picker([4, 5])

class Lengths:
    let picked: list[int] = [n for n in picker()?.pick(len) ?? []]

assert Lengths.picked == [2]

def outer() -> list[int]:
    def first(xs: list[int]) -> int:
        return xs[0]
    class Inner:
        let picked: list[int] = [n for n in picker()?.pick(first) ?? []]
    return Inner.picked

assert outer() == [4]

# `?!` passes an absent receiver through and force-unwraps the present one, whose own
# absence raises
def maybe(state: int) -> int??:
    calls.append("maybe")
    if state == 0:
        return None
    if state == 1:
        return Some(None)
    return Some(5)

def forced(state: int) -> int?:
    return maybe(state)?!

def raises(state: int) -> bool:
    try:
        forced(state)
    except RuntimeError:
        return True
    return False

calls.clear()
assert forced(0) is None and forced(2) == 5 and calls == ["maybe", "maybe"]
assert raises(1)
assert maybe(2)?!.bit_length() == 3 and maybe(0)?!.bit_length() is None
assert maybe(0)?!?.bit_length() is None
assert [x for x in [maybe(2)?!]] == [5]

class Forced:
    let element: list[int?] = [maybe(state)?! for state in [0, 2]]

assert Forced.element == [None, 5]

# the wrapper is opened wherever the checker reads one, behind an alias too, and a wrapped
# optional of a wrapped optional is opened once by the `?` and once by the `!`
type Maybe = int??

def through_alias(w: Maybe) -> int?:
    return w?!

def deep(w: int???) -> int?:
    return w?!

assert through_alias(maybe(0)) is None and through_alias(maybe(2)) == 5
assert deep(None) is None and deep(Some(maybe(2))) == 5
for absent in [lambda: through_alias(maybe(1)), lambda: deep(Some(None))]:
    try:
        absent()
    except RuntimeError:
        pass
    else:
        raise AssertionError("a present `None` raises")

# so does a coalesce, an alias that is an arm of a union, and a present value that is an alias
def coalesced(w: Maybe) -> int?:
    return w ?? 0

def either(u: Maybe | None) -> int?:
    return u ?? 0

class Box[T]:
    def __init__(self, v: T?):
        self.v = v

def boxed(b: Box[Maybe]) -> int?:
    return b.v?!

assert coalesced(maybe(2)) == 5 and coalesced(maybe(1)) is None and coalesced(None) == 0
assert either(maybe(2)) == 5 and either(None) == 0
assert boxed(Box[Maybe](Some(maybe(2)))) == 5 and boxed(Box[Maybe](None)) is None

# a union with an arm that is not the wrapper is read as it is, a wrapper it holds included
def mixed_or(e: (int??) | str) -> object:
    return e ?? 0

assert mixed_or("s") == "s" and mixed_or(maybe(2)) == maybe(2) and mixed_or(None) == 0

# an extension member read through a chain is its backing function, applied to the receiver
# that is present
extension int:
    def double(self) -> int:
        return self * 2

    @property
    def halved(self) -> int:
        return self // 2

class Counter:
    def __init__(self, count: int?):
        self.count = count

    def get(self) -> int:
        return self.count ?? 0

def doubled(c: Counter?) -> list[int?]:
    return [c?.count?.double(), c?.get().double(), c?.count?.halved, (c?.get()).double()]

assert doubled(Counter(6)) == [12, 12, 3, 12]
assert doubled(Counter(None)) == [None, 0, None, 0]
assert doubled(None) == [None, None, None, None]
assert maybe(2)?!.double() == 10 and maybe(0)?!.double() is None

# a chain is read the same way wherever it is written: assigned, as a default, in a lambda and in
# a comprehension with a declared type
def counter(count: int?) -> Counter?:
    return Counter(count)

assigned: int? = counter(4)?.count?.double()
assert assigned == 8

def defaulted(x: int? = counter(5)?.get().double()) -> int?:
    return x

assert defaulted() == 10

seen: list[int?] = []

def keep(f: () -> None) -> () -> None:
    return f

def deco(n: int?) -> (() -> None) -> () -> None:
    seen.append(n)
    return keep

@deco(counter(4)?.count?.double())
def decorated():
    pass

assert seen == [8]

def nested(c: Counter?) -> list[int?]:
    later = lambda: c?.count?.double()
    listed: list[int?] = [c?.get().double() for _ in range(2)]
    keyed: dict[str, int?] = {"k": c?.count?.halved}
    return [later(), *listed, keyed["k"]]

assert nested(Counter(6)) == [12, 12, 12, 3]
assert nested(None) == [None, None, None, None]

# the parentheses opened ahead of a chain close where they were written, around and after the
# extension calls among its trailers
def grouped(n: int?) -> list[int?]:
    return [
        (n?.double().double().__add__(1)).__neg__(),
        ((n?.double()).double()).__neg__(),
        ((n?.double().double()).__add__(1)).double(),
    ]

assert grouped(3) == [-13, -12, 26]
assert grouped(None) == [None, None, None]

# an extension method's context parameter is filled in through a chain
extension int:
    def tag(self, context label: str) -> str:
        return f"{label}:{self}"

context label = "L"

def tagged(n: int?) -> str?:
    return n?.tag()

assert tagged(3) == "L:3" and tagged(None) is None

# a value of a type variable is read as it is, so one that holds a wrapper hands it on
def force[T](t: T) -> T:
    return t!

def kind[T](t: T) -> str?:
    return t?.__class__.__name__

def raises_on(f: () -> object) -> bool:
    try:
        f()
    except RuntimeError:
        return True
    return False

wrapped: str?? = Some("a")
assert force(wrapped) === wrapped and force(3) == 3 and raises_on(lambda: force(None))
assert kind(wrapped) == "Optional" and kind(3) == "int" and kind(None) is None

print("ok")
"#;

#[test]
fn optional_chains_run_correctly() {
    let Some(python) = python(PythonVersion::PY39) else {
        return;
    };

    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    let transpiled = transpile(CHAINS, &config).expect("transpile should succeed");
    let output = Command::new(&python.command)
        .arg("-c")
        .arg(&transpiled)
        .output()
        .expect("failed to spawn python");

    assert!(
        output.status.success(),
        "transpiled optional chain program failed on {python}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
}
