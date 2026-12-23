//! runs a call that is solved once for each alternative of a union argument on a real
//! interpreter. the callee is given its type arguments, so which specialization it runs as is
//! what it prints

use std::process::Command;

use by_transforms::{Config, PythonVersion, transpile};

mod common;
mod interpreters;

const PROGRAM: &str = r#"
ran: list[object] = []

def kind[T](t: T) -> tuple[T, T]:
    ran.append(T)
    return t, t

def took() -> list[object]:
    seen = list(ran)
    ran.clear()
    return seen

def either(x: int | str):
    kind(x)

either(int("1"))
either(str(2))
assert took() == [int, str], "the argument picks the specialization"

def by_name(x: int | str):
    kind(t=x)

by_name(str(2))
assert took() == [str], "a keyword argument picks it too"

def pair[A, B](a: A, b: B) -> tuple[A, B]:
    ran.append((A, B))
    return a, b

def both(x: int | str, y: bytes | None):
    pair(x, y)

both(int("1"), None)
both(str(2), bytes(1))
assert took() == [(int, None), (str, bytes)], "every combination has a specialization"

# one specialization covers every alternative, and splitting it says nothing more
def same[T](t: T) -> T:
    ran.append(T)
    return t

def joint(x: int | str):
    same(x)

joint(int("1"))
assert took() == [int | str], "a result that is the same either way is solved once"

count = 0

def once(x: int | str) -> int | str:
    global count
    count += 1
    return x

kind(once(str(2)))
assert count == 1, "an argument is evaluated once"
assert took() == [str]

# the caller says which alternative its own parameter is
def first[T](data: list[T]) -> T:
    ran.append(T)
    return data[0]

def forwards(data: list[int] | list[str]):
    first(data)

forwards(["a"])
forwards([1])
assert took() == [str, int], "a parameter's type argument is the caller's"

def names(data: list[int] | list[str]):
    (first[int] & first[str])(data)

names(["a"])
names([1])
assert took() == [str, int], "the `&` form takes the caller's too"

class Pair[A, B]:
    init(x: tuple[A, B])

    def arguments(self) -> tuple[object, object]:
        return (A, B)

def made(x: tuple[int, int] | tuple[str, str]) -> Pair[int, int] | Pair[str, str]:
    return Pair(x)

assert made((int("1"), int("2"))).arguments() == (int, int), "a class is specialized"
assert made((str(1), str(2))).arguments() == (str, str)

def written(x: tuple[int, int] | tuple[str, str]):
    return (Pair[int, int] & Pair[str, str])(x)

assert written((int("1"), int("2"))).arguments() == (int, int), "the `&` form picks one"
assert written((str(1), str(2))).arguments() == (str, str)

(kind[int] & kind[str])(str(2))
assert took() == [str], "a known argument needs no test"

# a truthy value is told apart as any other is
def narrowed(x: int | str):
    if x:
        kind(x)
        (kind[int] & kind[str])(x)

narrowed(int("1"))
narrowed(str(2))
assert took() == [int, int, str, str], "a narrowed argument picks the specialization"

# every place a call can be written
def stored(x: int | str):
    seen = {}
    seen[(kind[int] & kind[str])(x)] = 1
    seen["a"] = (kind[int] & kind[str])(x)

stored(int("1"))
assert took() == [int, int], "a key and a value of a dict being filled are lowered"

def named[T](t: T) -> ((object) -> object):
    ran.append(T)
    return lambda decorated: decorated

def decorates(x: int | str):
    @(named[int] & named[str])(x)
    def decorated(): ...

decorates(str(2))
assert took() == [str], "a decorator is lowered"

# where no test tells the alternatives apart, one specialization covers them all
def lists() -> list[int] | list[str]:
    return [1]

def forward[T](t: T) -> tuple[T, T]:
    return kind(t)

class Cell[T]:
    init(value: T)

    def get(self) -> T:
        raise ValueError

forward(lists())
assert took() == [list[int] | list[str]], "a function that forwards is given it"
assert Cell(lists()) is Cell[list[int] | list[str]], "a class records it"

# nothing the checker accepted, as untyped code may pass
import typing

untyped: typing.Any = either
try:
    untyped(1.5)
except TypeError as error:
    assert "cannot tell which specialization" in str(error), str(error)
else:
    raise AssertionError("an argument of no alternative is refused")

# a function that erases its type arguments runs the same for each
def erased[T](t: T) -> T:
    return t

# `_` is one type argument, so the call is given one that covers every alternative
def left_out(x: int | str):
    kind[_](x)
    pair[_, bytes](x, b"")

left_out(int("1"))
assert took() == [int | str, (int | str, bytes)], "a type argument left out is one type"

def plain(x: int | str):
    return (erased[int] & erased[str])(x)

assert plain(int("1")) == 1

print("ok")
"#;

#[test]
fn a_call_runs_as_the_specialization_its_arguments_are() {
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
