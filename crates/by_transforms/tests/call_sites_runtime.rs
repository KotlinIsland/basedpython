//! Runtime test for the sites calls are given.
//!
//! A `context` parameter of type `CallSite` is filled at each call with the site of that call:
//! a constant the module builds once, or inside a function with a site of its own, that site's
//! child for the call. This test runs the result, so a site that the lowering names wrongly,
//! builds twice or fails to memoize shows up as a failed identity check.

use std::process::Command;

use by_transforms::{Config, PythonVersion, transpile};

mod interpreters;

const PROGRAM: &str = r#"
def state(initial: int, context site: CallSite) -> CallSite:
    return site

# the two branches are two calls, and a call repeated by a loop is one
def branch(flag: bool) -> CallSite:
    if flag:
        return state(1)
    else:
        return state(2)

assert branch(True) === branch(True)
assert branch(True) !== branch(False)
let looped = [state(i) for i in range(3)]
assert looped[0] === looped[2]

# a helper that declares a site gives each call of its own a child of that site, the same
# children for the same call of the helper however often it runs
def helper(context site: CallSite) -> (CallSite, CallSite):
    return (state(0), state(1))

let runs = [helper() for _ in range(2)]
let (first, second) := runs[0]
let (again, _) := runs[1]
assert first !== second
assert first === again
assert first.parent === again.parent
assert first.parent !== None

# the children one call of the helper makes for two calls of it are at one place, and keyed
# apart, by the key of the site they are the children of
let (one, _) := helper()
let (other, _) := helper()
assert (one.start_line, one.start_column) == (other.start_line, other.start_column)
assert one.key != other.key
assert one.key != one.parent!.key

# a site's child is made once
let root = state(0)
assert root.at(first.location) === root.at(first.location)

# the location of a nested site is the outermost call that was written
def outer(context site: CallSite) -> CallSite:
    let (inner, _) := helper()
    return inner

let nested = outer()
assert nested.location === nested.parent!.parent!
assert nested.location.parent === None

# an explicit site is passed as it is
let saved = state(0)
assert state(1, site=saved) === saved

# a call through a function value of a callable type is given its own site
let through: (int, context site: CallSite) -> CallSite = state
let via = through(5)
assert via !== saved
assert via.name == "via", via.name

# what a site says of the call
let count = state(0)
assert count.name == "count", count.name
assert count.file == "input.by", count.file
assert (count.start_line, count.end_line) == (COUNT_LINE, COUNT_LINE), (count.start_line, count.end_line)
assert (count.start_column, count.end_column) == (13, 21), (count.start_column, count.end_column)
assert count.parent === None

# a site is passed beside the arguments filled from `context` declarations
def logged(x: int, context level: str, context site: CallSite) -> (str, CallSite):
    return (level, site)

def use_logged() -> (str, CallSite):
    context level = "info"
    return logged(1)

let (level, logged_at) := use_logged()
assert level == "info"
assert logged_at === use_logged()[1]

# and through each lowering that writes the call itself: an implicit receiver, an extension
# method, an optional chain, and a trailing block with or without parentheses
def at_int(x: int, context site: CallSite) -> CallSite:
    return site

def through_receiver(handler: int.(context site: CallSite) -> CallSite) -> CallSite:
    let receiver = 3
    return receiver.handler()

assert through_receiver(at_int) === through_receiver(at_int)

extension int:
    def site_of(self, context site: CallSite) -> CallSite:
        return site

let extended = (1).site_of()
assert extended.name == "extended", extended.name

class Box:
    def site_of(self, context site: CallSite) -> CallSite:
        return site

def chained(box: Box?) -> CallSite?:
    return box?.site_of()

assert chained(Box()) === chained(Box())
assert chained(None) === None

def each(fn: () -> None, context site: CallSite) -> CallSite:
    fn()
    return site

let blocked = each():
    pass
let bare = each:
    pass
assert blocked !== bare
assert (blocked.name, bare.name) == ("blocked", "bare"), (blocked.name, bare.name)

# each branch of an `if` written as a value is a call of its own
def pick(flag: bool) -> CallSite:
    let picked = if flag:
        state(0)
    else:
        state(1)
    return picked

assert pick(True) === pick(True)
assert pick(True) !== pick(False)

# a class attribute holding a site is annotated with the class it is an instance of
class Form:
    total = state(0)
    asked = CallSite.here()

assert isinstance(Form.total, CallSite) and isinstance(Form.asked, CallSite)

# python's own callers ask for theirs, one site for each place it is asked from
let asked = [CallSite.here() for _ in range(2)]
assert asked[0] === asked[1]
assert asked[0].name === None

# a column of `here` counts characters, and two files of the same code are asked from two places
import linecache
let source = "x = 'é'; site = CallSite.here()\n"
var sites: list[object] = []
for file in ["<first>", "<second>"]:
    linecache.cache[file] = (len(source), None, [source], file)
    let scope: dict[str, object] = {"CallSite": CallSite}
    exec(compile(source, file, "exec"), scope)
    sites.append(scope["site"])
let (in_first, in_second) := (sites[0] cast! CallSite, sites[1] cast! CallSite)
assert (in_first.file, in_second.file) == ("<first>", "<second>"), (in_first, in_second)
assert in_first.start_column == 17, in_first.start_column

# the site a call passes on is the child of the site of the nearest function declaring one,
# whatever the parameter's name is bound to where the call is written
let elsewhere = state(0)

def in_a_block(context site: CallSite) -> CallSite:
    if True:
        let site = 3
        assert site == 3
    return state(1)

def after_a_loop(context site: CallSite) -> CallSite:
    for site in [elsewhere]:
        pass
    return state(2)

def after_del(context site: CallSite) -> CallSite:
    del site
    return state(3)

def in_a_comprehension(context site: CallSite) -> CallSite:
    return [state(4) for site in [elsewhere]][0]

def rebinds_nonlocal(context site: CallSite) -> CallSite:
    def inner() -> CallSite:
        nonlocal site
        site = elsewhere
        return state(5)
    return inner()

def in_a_default(context site: CallSite) -> CallSite:
    def inner(made: CallSite = state(6), site: int = 5) -> CallSite:
        return made
    return inner()

def in_a_default_beside_a_site(context site: CallSite) -> CallSite:
    def inner(made: CallSite = state(7), context site: CallSite) -> CallSite:
        return made
    return inner()

def untyped_default(context site: CallSite) -> CallSite:
    def inner(context site = state(8)) -> CallSite:
        return site
    return inner()

let in_block = in_a_block()
let after_loop = after_a_loop()
let after_deleting = after_del()
let in_comprehension = in_a_comprehension()
let after_nonlocal = rebinds_nonlocal()
let in_default = in_a_default()
let beside_a_site = in_a_default_beside_a_site()
let untyped = untyped_default()
for (made, bound) in [
    (in_block, "in_block"),
    (after_loop, "after_loop"),
    (after_deleting, "after_deleting"),
    (in_comprehension, "in_comprehension"),
    (after_nonlocal, "after_nonlocal"),
    (in_default, "in_default"),
    (beside_a_site, "beside_a_site"),
    (untyped, "untyped"),
]:
    assert made.parent!.name == bound, (made, bound)

# a lambda binds its site as its body starts
let through_lambda: (context site: CallSite) -> CallSite = lambda context site: [
    state(9) for site in [elsewhere]
][0]
assert through_lambda(site=saved).parent === saved

# a receiver's member named as the parameter is the member, and the calls in the block are
# given children of the function's site
class Builder:
    site: int = 0

    def add(self, made: CallSite) -> CallSite:
        return made

def make(fn: Builder.() -> None):
    fn(Builder())

def build(context site: CallSite) -> CallSite?:
    var made: CallSite? = None
    make:
        assert site == 0
        made = add(state(10))
    return made

let built = build()
assert built!.parent!.name == "built"

# a private parameter of a method is passed by the name python mangles it to
class Mangled:
    def tracked(self, context __site: CallSite) -> CallSite:
        return state(11)

    def again(self) -> CallSite:
        return self.tracked()

let mangled = Mangled().tracked()
assert mangled.parent!.name == "mangled"
assert Mangled().again().parent!.name === None

# an argument list ending in a comma and a comment
let commented = state(
    0,  # the initial value
)
assert commented.name == "commented"

# a site is its own copy, and can't be pickled
import copy
import pickle
assert copy.copy(saved) === saved
assert copy.deepcopy(saved) === saved
assert copy.deepcopy([saved])[0] === saved
var refused = False
try:
    pickle.dumps(saved)
except TypeError:
    refused = True
assert refused

print("ok")
"#;

#[test]
fn calls_are_given_their_sites() {
    let Some(interpreter) = interpreters::oldest(PythonVersion::PY312, "", "") else {
        return;
    };
    let target = interpreter.version.min(PythonVersion::PY313);
    let config = Config {
        min_version: target,
        ..Config::default()
    };
    let program = PROGRAM.trim_start();
    let count_line = program
        .lines()
        .position(|line| line == "let count = state(0)")
        .map(|index| index + 1)
        .expect("the program binds `count`");
    let program = program.replace("COUNT_LINE", &count_line.to_string());
    let transpiled = transpile(&program, &config).expect("transpile should succeed");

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
