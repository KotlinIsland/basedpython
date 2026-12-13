use ruff_python_ast::helpers::{trailing_block_assignments, trailing_block_may_end_deleted};
use ruff_python_parser::parse_module;

/// whether a block whose statements are `body` may complete with `name` deleted
fn may_end_deleted(body: &str, name: &str, once: bool) -> bool {
    let parsed = parse_module(body).expect("the block should parse");
    trailing_block_may_end_deleted(parsed.suite(), name, once)
}

#[test]
fn assignments_are_the_targets_a_block_assigns() {
    let parsed = parse_module(
        "\
a = it
b += 1
for c in []: pass
with open('f') as d: pass
if (e := 1): pass
f: int = 2
import g
def h(): i = 1
try:
    pass
except ValueError as j:
    pass
[k for k in []]
a = 3
",
    )
    .expect("the block should parse");
    let names: Vec<&str> = trailing_block_assignments(parsed.suite())
        .into_iter()
        .map(|name| name.id.as_str())
        .collect();
    assert_eq!(names, ["a", "b", "c", "d", "e"]);
}

#[test]
fn a_deletion_is_followed_in_order() {
    assert!(may_end_deleted("x = 1\ndel x\n", "x", false));
    assert!(!may_end_deleted("x = 1\ndel x\nx = 2\n", "x", false));
    assert!(!may_end_deleted("del y\n", "x", false));
    assert!(may_end_deleted("del x, y\n", "x", false));
}

#[test]
fn a_deletion_on_some_paths_may_be_the_end() {
    assert!(may_end_deleted("if c:\n    del x\n", "x", false));
    assert!(!may_end_deleted(
        "if c:\n    del x\n    x = 1\nelse:\n    x = 2\n",
        "x",
        false
    ));
    assert!(may_end_deleted(
        "match v:\n    case 1:\n        del x\n",
        "x",
        false
    ));
}

#[test]
fn a_loop_may_end_on_a_deletion_of_any_run() {
    assert!(may_end_deleted("for i in r:\n    del x\n", "x", false));
    assert!(!may_end_deleted(
        "for x in r:\n    del x\n    x = 1\n",
        "x",
        false
    ));
    assert!(may_end_deleted(
        "while c:\n    x = 1\n    del x\n    if d:\n        break\n    x = 2\n",
        "x",
        false
    ));
    assert!(!may_end_deleted(
        "while c:\n    del x\n    if d:\n        continue\n    x = 2\nx = 3\n",
        "x",
        false
    ));
}

#[test]
fn an_except_clause_deletes_its_name_however_it_is_left() {
    assert!(may_end_deleted(
        "try:\n    pass\nexcept E as x:\n    pass\n",
        "x",
        false
    ));
    assert!(may_end_deleted(
        "try:\n    pass\nexcept E as x:\n    return\nx = 1\n",
        "x",
        false
    ));
    assert!(!may_end_deleted(
        "try:\n    pass\nexcept E as x:\n    pass\nx = 1\n",
        "x",
        false
    ));
}

#[test]
fn an_exception_leaves_the_name_as_it_was_where_it_was_raised() {
    assert!(may_end_deleted(
        "try:\n    del x\n    f()\n    x = 1\nexcept E:\n    pass\n",
        "x",
        false
    ));
    assert!(may_end_deleted(
        "with m:\n    del x\n    f()\n    x = 1\n",
        "x",
        false
    ));
    // an exception that escapes the block completes no call of it
    assert!(!may_end_deleted("del x\nraise E\n", "x", false));
}

#[test]
fn a_finally_runs_on_every_way_out() {
    assert!(!may_end_deleted(
        "try:\n    del x\nfinally:\n    x = 1\n",
        "x",
        false
    ));
    assert!(may_end_deleted(
        "try:\n    return\nfinally:\n    del x\n",
        "x",
        false
    ));
}

#[test]
fn a_once_block_returns_from_the_function_around_its_call() {
    assert!(may_end_deleted("del x\nreturn\n", "x", false));
    assert!(!may_end_deleted("del x\nreturn\n", "x", true));
}
