//! Runtime test for calls a `.by` program writes `context` arguments into.
//!
//! The checker decides which `context` parameters a call leaves to be filled, and the
//! transpiler writes the arguments for them. Where the two read the callee differently, the
//! program checks clean and then fails at runtime with a missing argument, so this test runs the
//! result: a decorator that adds a `context` parameter to the function it wraps, calls through a
//! type alias and a bounded type variable of a callable type, a call through an implicit
//! receiver, and trailing blocks whose callee takes a `context` parameter after the callback.

use std::process::Command;

use by_transforms::{Config, PythonVersion, transpile};

mod interpreters;

const PROGRAM: &str = r#"
class Trace:
    def __init__(self, name: str):
        self.name = name

seen: list[str] = []

# the wrapper takes the `context` parameter between the pack's halves, and the call of the
# decorated function fills it
def traced[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P, context trace: Trace) -> R:
    def inner(*args: *P, context trace: Trace, **kwargs: **P) -> R:
        seen.append(trace.name)
        return fn(*args, **kwargs)
    return inner

@traced
def fetch(url: str, retries: int = 0) -> str:
    return url + str(retries)

def use_fetch() -> str:
    context trace = Trace("fetch")
    return fetch("u", retries=1)

assert use_fetch() == "u1", use_fetch()
assert seen == ["fetch"], seen

def show(x: int, context level: str) -> str:
    return f"{level}{x}"

# a call through an alias of a callable type, and through a type variable bounded by one
type Handler = (int, context level: str) -> str

def through_alias(handler: Handler) -> str:
    context level = "alias"
    return handler(1)

def through_bound[F: (int, context level: str) -> str](handler: F) -> str:
    context level = "bound"
    return handler(2)

assert through_alias(show) == "alias1", through_alias(show)
assert through_bound(show) == "bound2", through_bound(show)

# a call through an implicit receiver passes the receiver first and fills the rest
def through_receiver(handler: int.(context level: str) -> str) -> str:
    context level = "receiver"
    receiver = 3
    return receiver.handler()

assert through_receiver(show) == "receiver3", through_receiver(show)

# a trailing block binds the last parameter that isn't `context`, with or without the
# parentheses of an argument list
blocks: list[str] = []

def each(fn: () -> None, context level: str):
    blocks.append(level)
    fn()

def run_blocks():
    context level = "block"
    each():
        blocks.append("parenthesized")
    each:
        blocks.append("bare")

run_blocks()
assert blocks == ["block", "parenthesized", "block", "bare"], blocks

print("ok")
"#;

#[test]
fn context_arguments_are_written_where_the_checker_fills_them() {
    let Some(interpreter) = interpreters::oldest(PythonVersion::PY312, "", "") else {
        return;
    };
    let target = interpreter.version.min(PythonVersion::PY313);
    let config = Config {
        min_version: target,
        ..Config::default()
    };
    // `transpile` analyses the module with the checker, which is what fills the `context`
    // arguments
    let transpiled = transpile(PROGRAM, &config).expect("transpile should succeed");

    let output = Command::new(&interpreter.command)
        .arg("-c")
        .arg(&transpiled)
        .output()
        .expect("failed to spawn python");

    assert!(
        output.status.success(),
        "the transpiled program failed on {interpreter}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
    interpreters::ran(&interpreter, target);
}
