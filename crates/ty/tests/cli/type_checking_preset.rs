use insta_cmd::assert_cmd_snapshot;

use crate::CliTest;

/// A basedpython-only rule is enabled by default, and off under `ty-compatible`
#[test]
fn ty_compatible_disables_basedpython_rules() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "test.py",
        r#"
            a: int = True
            "#,
    )?;

    assert_cmd_snapshot!(case.command(), @"
    success: false
    exit_code: 1
    ----- stdout -----
    warning[bool-as-int]: `Literal[True]` is implicitly used as `int`
     --> test.py:2:10
      |
    2 | a: int = True
      |          ^^^^
    help: Write `int(...)` if the number is meant, or annotate `bool` if the flag is

    Found 1 diagnostic

    ----- stderr -----
    ");

    assert_cmd_snapshot!(case.command().arg("--type-checking-preset").arg("ty-compatible"), @"
    success: true
    exit_code: 0
    ----- stdout -----
    All checks passed!

    ----- stderr -----
    ");

    Ok(())
}

/// A python file's `-> bool | None` exit method may swallow by default, as it may at runtime. Under
/// `ty-compatible` it swallows nothing, as the typing specification has it
#[test]
fn ty_compatible_reads_exit_methods_by_the_typing_specification() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "test.py",
        r#"
            from typing import reveal_type

            class Ignore:
                def __enter__(self): ...
                def __exit__(self, *_: object) -> bool | None:
                    return True

            def f():
                x = 1
                with Ignore():
                    raise TypeError
                reveal_type(x)
            "#,
    )?;

    assert_cmd_snapshot!(case.command(), @"
    success: true
    exit_code: 0
    ----- stdout -----
    info[revealed-type]: Revealed type
      --> test.py:13:17
       |
    13 |     reveal_type(x)
       |                 ^ `Literal[1]`

    Found 1 diagnostic

    ----- stderr -----
    ");

    assert_cmd_snapshot!(case.command().arg("--type-checking-preset").arg("ty-compatible"), @"
    success: true
    exit_code: 0
    ----- stdout -----
    info[revealed-type]: Revealed type
      --> test.py:13:17
       |
    13 |     reveal_type(x)
       |                 ^ `Never`

    Found 1 diagnostic

    ----- stderr -----
    ");

    Ok(())
}

/// A project's own files follow its own setting even where only its editable install reaches them,
/// as `py-src` is no importable name, and where they hold a `by.typed` that doesn't mention it
#[test]
fn an_editable_install_of_the_project_reads_exit_methods_by_its_setting() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [project]
            name = "own"
            version = "0.1.0"
            requires-python = ">=3.13"

            [tool.ty.environment]
            python = "env"
            "#,
        ),
        ("env/pyvenv.cfg", "home = ./\nversion = 3.13"),
        (
            if cfg!(windows) {
                "env/Scripts/python.exe"
            } else {
                "env/bin/python"
            },
            "",
        ),
        ("py-src/own/by.typed", ""),
        (
            "py-src/own/__init__.py",
            r#"
            class Ignore:
                def __enter__(self): ...
                def __exit__(self, *_: object) -> bool | None:
                    return True
            "#,
        ),
        (
            "py-src/own/use.py",
            r#"
            from typing import reveal_type

            from own import Ignore

            def f():
                x = 1
                with Ignore():
                    raise TypeError
                reveal_type(x)
            "#,
        ),
    ])?;
    let source = case.root().join("py-src");
    case.write_file(
        if cfg!(windows) {
            "env/Lib/site-packages/own.pth"
        } else {
            "env/lib/python3.13/site-packages/own.pth"
        },
        source.to_str().expect("the test directory is utf-8"),
    )?;

    assert_cmd_snapshot!(case.command().arg("--output-format").arg("concise"), @"
    success: true
    exit_code: 0
    ----- stdout -----
    py-src/own/use.py:10:17: info[revealed-type] Revealed type: `Literal[1]`
    Found 1 diagnostic

    ----- stderr -----
    ");

    Ok(())
}

/// The exceptions a python file raises are tracked by default, so a `with` statement knows
/// what its context manager swallows. Under `ty-compatible` it follows the typing
/// specification, where `_GeneratorContextManager.__exit__` returning `bool | None` swallows
/// nothing
#[test]
fn ty_compatible_disables_python_exception_tracking() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "test.py",
        r#"
            from collections.abc import Generator
            from contextlib import contextmanager
            from typing import reveal_type

            @contextmanager
            def swallows_type_errors() -> Generator[None]:
                try:
                    yield
                except TypeError:
                    pass

            def f():
                x = 1
                with swallows_type_errors():
                    raise TypeError
                reveal_type(x)
            "#,
    )?;

    assert_cmd_snapshot!(case.command(), @"
    success: true
    exit_code: 0
    ----- stdout -----
    info[revealed-type]: Revealed type
      --> test.py:17:17
       |
    17 |     reveal_type(x)
       |                 ^ `Literal[1]`

    Found 1 diagnostic

    ----- stderr -----
    ");
    assert_cmd_snapshot!(case.command().arg("--type-checking-preset").arg("ty-compatible"), @"
    success: true
    exit_code: 0
    ----- stdout -----
    info[revealed-type]: Revealed type
      --> test.py:17:17
       |
    17 |     reveal_type(x)
       |                 ^ `Never`

    Found 1 diagnostic

    ----- stderr -----
    ");

    Ok(())
}

/// A basedpython analysis option is on by default, and off under `ty-compatible`
#[test]
fn ty_compatible_disables_basedpython_analysis() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "test.py",
        r#"
            from typing import reveal_type

            def f[T]() -> T:
                raise NotImplementedError

            reveal_type(f())
            "#,
    )?;

    assert_cmd_snapshot!(case.command(), @"
    success: true
    exit_code: 0
    ----- stdout -----
    info[revealed-type]: Revealed type
     --> test.py:7:13
      |
    7 | reveal_type(f())
      |             ^^^ `Never`

    Found 1 diagnostic

    ----- stderr -----
    ");

    assert_cmd_snapshot!(case.command().arg("--type-checking-preset").arg("ty-compatible"), @"
    success: true
    exit_code: 0
    ----- stdout -----
    info[revealed-type]: Revealed type
     --> test.py:7:13
      |
    7 | reveal_type(f())
      |             ^^^ `Unknown`

    Found 1 diagnostic

    ----- stderr -----
    ");

    Ok(())
}

/// A `.py` float literal is inferred as a literal type by default, and as `float` under
/// `ty-compatible`
#[test]
fn ty_compatible_infers_a_float_literal_as_float() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "test.py",
        r#"
            from typing import reveal_type

            reveal_type(1 / 2)
            "#,
    )?;

    assert_cmd_snapshot!(case.command(), @"
    success: true
    exit_code: 0
    ----- stdout -----
    info[revealed-type]: Revealed type
     --> test.py:4:13
      |
    4 | reveal_type(1 / 2)
      |             ^^^^^ `0.5`

    Found 1 diagnostic

    ----- stderr -----
    ");

    assert_cmd_snapshot!(case.command().arg("--type-checking-preset").arg("ty-compatible"), @"
    success: true
    exit_code: 0
    ----- stdout -----
    info[revealed-type]: Revealed type
     --> test.py:4:13
      |
    4 | reveal_type(1 / 2)
      |             ^^^^^ `float`

    Found 1 diagnostic

    ----- stderr -----
    ");

    Ok(())
}

/// A literal operation that raises is inferred as `Never` by default, and as the type it would
/// produce under `ty-compatible`
#[test]
fn ty_compatible_infers_a_raising_literal_operation_as_its_return_type() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "test.py",
        r#"
            from typing import reveal_type

            reveal_type(1 << -1)
            "#,
    )?;

    assert_cmd_snapshot!(case.command(), @"
    success: true
    exit_code: 0
    ----- stdout -----
    info[revealed-type]: Revealed type
     --> test.py:4:13
      |
    4 | reveal_type(1 << -1)
      |             ^^^^^^^ `Never`

    Found 1 diagnostic

    ----- stderr -----
    ");

    assert_cmd_snapshot!(case.command().arg("--type-checking-preset").arg("ty-compatible"), @"
    success: true
    exit_code: 0
    ----- stdout -----
    info[revealed-type]: Revealed type
     --> test.py:4:13
      |
    4 | reveal_type(1 << -1)
      |             ^^^^^^^ `int`

    Found 1 diagnostic

    ----- stderr -----
    ");

    Ok(())
}

/// `isinstance` narrows to the top materialization of a generic class, and to its `Unknown`
/// specialization under `ty-compatible`
#[test]
fn ty_compatible_disables_strict_generic_narrowing() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "test.py",
        r#"
            from typing import reveal_type

            def f(x: object):
                if isinstance(x, list):
                    reveal_type(x)
            "#,
    )?;

    assert_cmd_snapshot!(case.command(), @"
    success: true
    exit_code: 0
    ----- stdout -----
    info[revealed-type]: Revealed type
     --> test.py:6:21
      |
    6 |         reveal_type(x)
      |                     ^ `list[*]`
    info: Declared type: `object`

    Found 1 diagnostic

    ----- stderr -----
    ");

    assert_cmd_snapshot!(case.command().arg("--type-checking-preset").arg("ty-compatible"), @"
    success: true
    exit_code: 0
    ----- stdout -----
    info[revealed-type]: Revealed type
     --> test.py:6:21
      |
    6 |         reveal_type(x)
      |                     ^ `list[Unknown]`
    info: Declared type: `object`

    Found 1 diagnostic

    ----- stderr -----
    ");

    Ok(())
}

/// A `NewType` in a class body is expected to be named by its class by default, and by the
/// variable alone under `ty-compatible`
#[test]
fn ty_compatible_expects_an_unqualified_class_attribute_name() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "test.py",
        r#"
            from typing import NewType

            class C:
                Id = NewType("Id", int)
            "#,
    )?;

    assert_cmd_snapshot!(case.command(), @r#"
    success: false
    exit_code: 1
    ----- stdout -----
    warning[mismatched-newtype-name]: The name passed to `NewType` must match the variable it is assigned to, qualified by its enclosing classes
     --> test.py:5:18
      |
    5 |     Id = NewType("Id", int)
      |                  ^^^^ Expected "C.Id", got "Id"
    help: Use `"C.Id"` as the name
      |
    4 | class C:
      -     Id = NewType("Id", int)
    5 +     Id = NewType("C.Id", int)
      |
    note: This is an unsafe fix and may change runtime behavior

    Found 1 diagnostic

    ----- stderr -----
    "#);

    assert_cmd_snapshot!(case.command().arg("--type-checking-preset").arg("ty-compatible"), @"
    success: true
    exit_code: 0
    ----- stdout -----
    All checks passed!

    ----- stderr -----
    ");

    Ok(())
}

/// The `analysis` table still wins over the preset it started from
#[test]
fn analysis_beats_the_preset() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [tool.ty]
            type-checking-preset = "ty-compatible"

            [tool.ty.analysis]
            precise-unsolved-typevars = true
            "#,
        ),
        (
            "test.py",
            r#"
            from typing import reveal_type

            def f[T]() -> T:
                raise NotImplementedError

            reveal_type(f())
            "#,
        ),
    ])?;

    assert_cmd_snapshot!(case.command(), @"
    success: true
    exit_code: 0
    ----- stdout -----
    info[revealed-type]: Revealed type
     --> test.py:7:13
      |
    7 | reveal_type(f())
      |             ^^^ `Never`

    Found 1 diagnostic

    ----- stderr -----
    ");

    Ok(())
}

/// A rule the preset leaves out can't be enabled, and naming it is reported
#[test]
fn ty_compatible_rejects_a_basedpython_rule() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [tool.ty]
            type-checking-preset = "ty-compatible"

            [tool.ty.rules]
            bool-as-int = "error"
            "#,
        ),
        (
            "test.py",
            r#"
            a: int = True
            "#,
        ),
    ])?;

    assert_cmd_snapshot!(case.command(), @r#"
    success: false
    exit_code: 1
    ----- stdout -----
    warning[unknown-rule]: Rule `bool-as-int` is a basedpython rule, which the `ty-compatible` type checking preset does not include
     --> pyproject.toml:6:1
      |
    6 | bool-as-int = "error"
      | ^^^^^^^^^^^

    Found 1 diagnostic

    ----- stderr -----
    "#);

    Ok(())
}

/// `rules = { all = ... }` does not resurrect a rule the preset leaves out
#[test]
fn ty_compatible_ignores_all_selector_for_basedpython_rules() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [tool.ty]
            type-checking-preset = "ty-compatible"

            [tool.ty.rules]
            all = "error"
            "#,
        ),
        (
            "test.py",
            r#"
            a: int = True
            "#,
        ),
    ])?;

    assert_cmd_snapshot!(case.command(), @"
    success: true
    exit_code: 0
    ----- stdout -----
    All checks passed!

    ----- stderr -----
    ");

    Ok(())
}

/// A diagnostic ty ships disabled is on under the default preset, and off again under
/// `ty-compatible`
#[test]
fn ty_compatible_restores_tys_disabled_rules() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "test.py",
        // no `-> None`: a `def` that leaves it out already returns `None`, and writing it
        // would draw `redundant-return-annotation` into a snapshot about another rule
        r#"
            def f(flag: bool):
                if flag:
                    x = 1
                print(x)
            "#,
    )?;

    assert_cmd_snapshot!(case.command(), @"
    success: false
    exit_code: 1
    ----- stdout -----
    error[possibly-unresolved-reference]: Name `x` used when possibly not defined
     --> test.py:5:11
      |
    5 |     print(x)
      |           ^

    Found 1 diagnostic

    ----- stderr -----
    ");

    assert_cmd_snapshot!(case.command().arg("--type-checking-preset").arg("ty-compatible"), @"
    success: true
    exit_code: 0
    ----- stdout -----
    All checks passed!

    ----- stderr -----
    ");

    Ok(())
}
