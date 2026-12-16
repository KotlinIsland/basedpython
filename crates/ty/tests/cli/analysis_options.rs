use insta_cmd::assert_cmd_snapshot;

use crate::CliTest;

/// ty ignores `type: ignore` comments when setting `respect-type-ignore-comments=false`
#[test]
fn respect_type_ignore_comments_is_turned_off() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "test.py",
        r#"
            y = a + 5  # type: ignore
            "#,
    )?;

    // Assert that there's an `unresolved-reference` diagnostic (error).
    assert_cmd_snapshot!(case.command(), @"
    success: true
    exit_code: 0
    ----- stdout -----
    All checks passed!

    ----- stderr -----
    ");

    assert_cmd_snapshot!(case.command().arg("--config").arg("analysis.respect-type-ignore-comments=false"), @"
    success: false
    exit_code: 1
    ----- stdout -----
    error[unresolved-reference]: Name `a` used when not defined
     --> test.py:2:5
      |
    2 | y = a + 5  # type: ignore
      |     ^

    Found 1 diagnostic

    ----- stderr -----
    ");

    Ok(())
}

/// Basic override functionality: override analysis options for a specific file
#[test]
fn overrides_basic() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [tool.ty.analysis]
            respect-type-ignore-comments = true

            [[tool.ty.overrides]]
            include = ["tests/**"]

            [tool.ty.overrides.analysis]
            respect-type-ignore-comments = false
            "#,
        ),
        (
            "main.py",
            r#"
            print(x)  # type: ignore  # ignore respected (global)
            "#,
        ),
        (
            "tests/test_main.py",
            r#"
            print(x)  # type: ignore  # ignore not-respected (override)
            "#,
        ),
    ])?;

    assert_cmd_snapshot!(case.command(), @"
    success: false
    exit_code: 1
    ----- stdout -----
    error[unresolved-reference]: Name `x` used when not defined
     --> tests/test_main.py:2:7
      |
    2 | print(x)  # type: ignore  # ignore not-respected (override)
      |       ^

    Found 1 diagnostic

    ----- stderr -----
    ");

    Ok(())
}

/// A float constant widens as the module widening it does, whichever module wrote it: a
/// `strict-float` module holds a constant from a loose one to `float`, and a loose module widens a
/// strict module's constant to `int | float`
#[test]
fn a_float_constant_widens_by_the_strict_float_of_the_module_widening_it() -> anyhow::Result<()> {
    let widenings = r#"
        from typing import TypeVar, reveal_type
        from {origin} import HALF

        class K:
            v = HALF

        reveal_type(K().v)
        K().v = 1

        def scale(factor=HALF):
            return factor

        scale(1)
        reveal_type([HALF])

        T = TypeVar("T")

        def wrap(x: T) -> list[T]:
            return [x]

        reveal_type(wrap(HALF))
        "#;
    let strict = widenings.replace("{origin}", "loose_constant");
    let loose = widenings.replace("{origin}", "strict_constant");
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [[tool.ty.overrides]]
            include = ["strict.py", "strict_constant.py"]

            [tool.ty.overrides.analysis]
            strict-float = true
            "#,
        ),
        ("strict_constant.py", "HALF = 0.5\n"),
        ("loose_constant.py", "HALF = 0.5\n"),
        ("strict.py", strict.as_str()),
        ("loose.py", loose.as_str()),
    ])?;

    assert_cmd_snapshot!(case.command().arg("--output-format").arg("concise"), @"
    success: false
    exit_code: 1
    ----- stdout -----
    loose.py:8:13: info[revealed-type] Revealed type: `int | float`
    loose.py:14:1: warning[unused-return-value] The result of this call is unused
    loose.py:15:13: info[revealed-type] Revealed type: `list[int | float]`
    loose.py:22:13: info[revealed-type] Revealed type: `list[int | float]`
    strict.py:8:13: info[revealed-type] Revealed type: `float`
    strict.py:9:1: error[invalid-assignment] Object of type `Literal[1]` is not assignable to attribute `v` of type `float`
    strict.py:14:1: warning[unused-return-value] The result of this call is unused
    strict.py:14:7: error[invalid-argument-type] Argument to function `scale` is incorrect: Argument type `Literal[1]` does not satisfy `float`, inferred for parameter `factor`
    strict.py:15:13: info[revealed-type] Revealed type: `list[float]`
    strict.py:22:13: info[revealed-type] Revealed type: `list[float]`
    Found 10 diagnostics

    ----- stderr -----
    ");

    Ok(())
}

/// Multiple overrides: later overrides take precedence
#[test]
fn overrides_precedence() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [tool.ty.analysis]
            respect-type-ignore-comments = true

            # First override: all test files
            [[tool.ty.overrides]]
            include = ["tests/**"]
            [tool.ty.overrides.analysis]
            respect-type-ignore-comments = false

            # Second override: specific test file (takes precedence)
            [[tool.ty.overrides]]
            include = ["tests/important.py"]
            [tool.ty.overrides.analysis]
            respect-type-ignore-comments = true
            "#,
        ),
        (
            "tests/test_main.py",
            r#"
            print(y)  # type: ignore (should be an error, because type ignores are disabled)
            "#,
        ),
        (
            "tests/important.py",
            r#"
            print(y)  # type: ignore (no error, because type ignores are enabled)
            "#,
        ),
    ])?;

    assert_cmd_snapshot!(case.command(), @"
    success: false
    exit_code: 1
    ----- stdout -----
    error[unresolved-reference]: Name `y` used when not defined
     --> tests/test_main.py:2:7
      |
    2 | print(y)  # type: ignore (should be an error, because type ignores are disabled)
      |       ^

    Found 1 diagnostic

    ----- stderr -----
    ");

    Ok(())
}

/// Override without analysis options inherit the global analysis options
#[test]
fn overrides_inherit_global() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [tool.ty.analysis]
            respect-type-ignore-comments = false

            [[tool.ty.overrides]]
            include = ["tests/**"]

            [tool.ty.overrides.rules]
            division-by-zero = "warn"

            [tool.ty.overrides.analysis]
            "#,
        ),
        (
            "main.py",
            r#"
            print(y)  # type: ignore ignore not-respected (global)
            "#,
        ),
        (
            "tests/test_main.py",
            r#"
            print(y)  # type: ignore ignore respected (inherited from global)
            "#,
        ),
    ])?;

    assert_cmd_snapshot!(case.command(), @"
    success: false
    exit_code: 1
    ----- stdout -----
    error[unresolved-reference]: Name `y` used when not defined
     --> main.py:2:7
      |
    2 | print(y)  # type: ignore ignore not-respected (global)
      |       ^

    error[unresolved-reference]: Name `y` used when not defined
     --> tests/test_main.py:2:7
      |
    2 | print(y)  # type: ignore ignore respected (inherited from global)
      |       ^

    Found 2 diagnostics

    ----- stderr -----
    ");

    Ok(())
}

/// `sound-types` is resolved per module: the module that *declares* a construct governs how its
/// types are inferred, and consumers see the result regardless of their own setting.
#[test]
fn sound_types_is_per_module() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [tool.ty.environment]
            python-version = "3.13"

            # a gradual module has to opt out of signature recovery too, or its own unannotated
            # parameters would be precise whatever `sound-types` says. return-type inference
            # is off as well, so the `-> None` below is not redundant
            [tool.ty.analysis]
            sound-types = false
            infer-unannotated-signatures = false
            return-type-inference = "never"

            [[tool.ty.overrides]]
            include = ["sound/**"]

            [tool.ty.overrides.analysis]
            sound-types = true
            "#,
        ),
        (
            // no `-> None`: a sound module already returns `None` without it, and writing it
            // would draw `redundant-return-annotation` into a snapshot about parameters
            "sound/lib.py",
            r#"
            def f(a=1): ...
            "#,
        ),
        (
            "gradual/lib.py",
            r#"
            def g(a=1) -> None: ...
            "#,
        ),
        (
            "gradual/main.py",
            r#"
            from sound.lib import f

            # `f` is declared in a sound module, so its signature is precise even here
            f("wrong")
            "#,
        ),
        (
            "sound/main.py",
            r#"
            from gradual.lib import g

            # `g` is declared in a gradual module, so its parameter stays gradual even here
            g("fine")
            "#,
        ),
    ])?;

    assert_cmd_snapshot!(case.command(), @r#"
    success: false
    exit_code: 1
    ----- stdout -----
    error[invalid-argument-type]: Argument to function `f` is incorrect
     --> gradual/main.py:5:3
      |
    5 | f("wrong")
      |   ^^^^^^^ Argument type `Literal["wrong"]` does not satisfy `int`, inferred for parameter `a`
    info: Parameter declared here
     --> sound/lib.py:2:7
      |
    2 | def f(a=1): ...
      |       ^

    Found 1 diagnostic

    ----- stderr -----
    "#);

    Ok(())
}

/// `sound-types` implies `return-type-inference = "always"` only where `return-type-inference` is
/// left out: the preset's `sound-types` loses to a written-out `"never"`, and an override's
/// `sound-types` beats the `"never"` of the table it overrides
#[test]
fn sound_types_implies_return_type_inference_by_precedence() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [tool.ty.environment]
            python-version = "3.13"

            # the default preset turns `sound-types` on, but this is written out
            [tool.ty.analysis]
            return-type-inference = "never"

            [[tool.ty.overrides]]
            include = ["sound/**"]

            [tool.ty.overrides.analysis]
            sound-types = true
            "#,
        ),
        (
            "gradual/lib.pyi",
            r#"
            def f() -> None: ...
            "#,
        ),
        (
            "sound/lib.pyi",
            r#"
            def f() -> None: ...
            "#,
        ),
    ])?;

    assert_cmd_snapshot!(case.command(), @"
    success: false
    exit_code: 1
    ----- stdout -----
    warning[redundant-return-annotation]: Redundant `-> None` return annotation
     --> sound/lib.pyi:2:12
      |
    2 | def f() -> None: ...
      |            ^^^^
    info: a `def` that leaves out its return type already returns `None`
    help: Remove the annotation

    Found 1 diagnostic

    ----- stderr -----
    ");

    Ok(())
}

/// what `sound-types = true` implies belongs to the table that writes it, so a table of higher
/// precedence setting only `sound-types = false` leaves it in place, whichever way the tables are
/// merged: `[tool.basedpython]` over `[tool.ty]`, one override over the root, and two overrides
/// over the root
#[test]
fn sound_types_implication_belongs_to_its_table() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [tool.basedpython]
            type-checking-preset = "ty-compatible"

            [tool.basedpython.analysis]
            sound-types = false

            [tool.ty.environment]
            python-version = "3.13"

            [tool.ty.analysis]
            sound-types = true

            [[tool.ty.overrides]]
            include = ["one/**", "two/**"]

            [tool.ty.overrides.analysis]
            sound-types = false

            [[tool.ty.overrides]]
            include = ["two/**"]

            [tool.ty.overrides.analysis]
            strict-float = true
            "#,
        ),
        (
            "root.pyi",
            r#"
            def f(): ...
            "#,
        ),
        (
            "one/lib.pyi",
            r#"
            def f(): ...
            "#,
        ),
        (
            "two/lib.pyi",
            r#"
            def f(): ...
            "#,
        ),
        (
            "main.py",
            r#"
            import root
            import one.lib
            import two.lib

            # each stub's module governs it, so each `f` returns `None`
            reveal_type(root.f())
            reveal_type(one.lib.f())
            reveal_type(two.lib.f())
            "#,
        ),
    ])?;

    assert_cmd_snapshot!(case.command().arg("--output-format=concise"), @"
    success: false
    exit_code: 1
    ----- stdout -----
    main.py:7:1: warning[undefined-reveal] `reveal_type` used without importing it
    main.py:7:13: info[revealed-type] Revealed type: `None`
    main.py:8:1: warning[undefined-reveal] `reveal_type` used without importing it
    main.py:8:13: info[revealed-type] Revealed type: `None`
    main.py:9:1: warning[undefined-reveal] `reveal_type` used without importing it
    main.py:9:13: info[revealed-type] Revealed type: `None`
    Found 6 diagnostics

    ----- stderr -----
    ");

    Ok(())
}

/// `precise-unsolved-typevars` is resolved per module: the module that *declares* a function
/// governs how a call leaving its type variables unsolved is solved, and callers see the result
/// regardless of their own setting.
#[test]
fn precise_unsolved_typevars_is_per_module() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [tool.ty.environment]
            python-version = "3.13"

            [[tool.ty.overrides]]
            include = ["gradual/**"]

            [tool.ty.overrides.analysis]
            precise-unsolved-typevars = false
            "#,
        ),
        (
            "precise/lib.py",
            r#"
            def f[T]() -> T:
                raise NotImplementedError
            "#,
        ),
        (
            "gradual/lib.py",
            r#"
            def g[T]() -> T:
                raise NotImplementedError
            "#,
        ),
        (
            "gradual/main.py",
            r#"
            from precise.lib import f
            from typing_extensions import reveal_type

            # `f` is declared in a precise module, so its unsolved type variable is `Never` here too
            reveal_type(f())
            "#,
        ),
        (
            "precise/main.py",
            r#"
            from gradual.lib import g
            from typing_extensions import reveal_type

            # `g` is declared in a gradual module, so its unsolved type variable stays `Unknown`
            reveal_type(g())
            "#,
        ),
    ])?;

    assert_cmd_snapshot!(case.command(), @"
    success: true
    exit_code: 0
    ----- stdout -----
    info[revealed-type]: Revealed type
     --> gradual/main.py:6:13
      |
    6 | reveal_type(f())
      |             ^^^ `Never`

    info[revealed-type]: Revealed type
     --> precise/main.py:6:13
      |
    6 | reveal_type(g())
      |             ^^^ `Unknown`

    Found 2 diagnostics

    ----- stderr -----
    ");

    Ok(())
}

/// `lexical-return-callable-typevars` is resolved per module: the module that *declares* a
/// function decides whether a type variable only its returned callable mentions stays on the
/// function, and callers see the result regardless of their own setting.
#[test]
fn lexical_return_callable_typevars_is_per_module() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [tool.ty.environment]
            python-version = "3.13"

            [[tool.ty.overrides]]
            include = ["lexical/**"]

            [tool.ty.overrides.analysis]
            lexical-return-callable-typevars = true
            "#,
        ),
        (
            "lexical/lib.py",
            r#"
            from typing import Callable

            def f[T]() -> Callable[[T], T]:
                raise NotImplementedError
            "#,
        ),
        (
            "moved/lib.py",
            r#"
            from typing import Callable

            def g[T]() -> Callable[[T], T]:
                raise NotImplementedError
            "#,
        ),
        (
            "moved/main.py",
            r#"
            from lexical.lib import f
            from typing_extensions import reveal_type

            # `f` is declared in a lexical module, so `T` stays on `f` here too
            reveal_type(f)
            "#,
        ),
        (
            "lexical/main.py",
            r#"
            from moved.lib import g
            from typing_extensions import reveal_type

            # `g` is declared in a module that moves `T`, so its returned callable is generic
            reveal_type(g)
            "#,
        ),
    ])?;

    assert_cmd_snapshot!(case.command(), @"
    success: true
    exit_code: 0
    ----- stdout -----
    info[revealed-type]: Revealed type
     --> lexical/main.py:6:13
      |
    6 | reveal_type(g)
      |             ^ `def g() -> ((T'return, /) -> T'return)`

    info[revealed-type]: Revealed type
     --> moved/main.py:6:13
      |
    6 | reveal_type(f)
      |             ^ `def f[T]() -> ((T, /) -> T)`

    Found 2 diagnostics

    ----- stderr -----
    ");

    Ok(())
}

/// `bivariant-unused-type-parameters` is resolved per module: the module that *declares* a
/// generic governs how the variance of a type parameter nothing mentions is inferred
#[test]
fn bivariant_unused_type_parameters_is_per_module() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [tool.ty.environment]
            python-version = "3.13"

            [tool.ty.analysis]
            bivariant-unused-type-parameters = false

            [[tool.ty.overrides]]
            include = ["bivariant/**"]

            [tool.ty.overrides.analysis]
            bivariant-unused-type-parameters = true
            "#,
        ),
        (
            "bivariant/lib.py",
            r#"
            class Bivariant[T]: ...
            "#,
        ),
        (
            "covariant/lib.py",
            r#"
            class Covariant[T]: ...
            "#,
        ),
        (
            "covariant/main.py",
            r#"
            from bivariant.lib import Bivariant

            class A: ...
            class B(A): ...

            # `Bivariant` is declared in a bivariant module, so it is bivariant even here
            widened: Bivariant[A] = Bivariant[B]()
            narrowed: Bivariant[B] = Bivariant[A]()
            "#,
        ),
        (
            "bivariant/main.py",
            r#"
            from covariant.lib import Covariant

            class A: ...
            class B(A): ...

            # `Covariant` is declared in a covariant module, so it stays covariant even here
            widened: Covariant[A] = Covariant[B]()
            narrowed: Covariant[B] = Covariant[A]()
            "#,
        ),
    ])?;

    assert_cmd_snapshot!(case.command(), @"
    success: false
    exit_code: 1
    ----- stdout -----
    error[invalid-assignment]: Object of type `Covariant[A]` is not assignable to `Covariant[B]`
     --> bivariant/main.py:9:26
      |
    9 | narrowed: Covariant[B] = Covariant[A]()
      |           ------------   ^^^^^^^^^^^^^^ Incompatible value of type `Covariant[A]`
      |           |
      |           Declared type

    Found 1 diagnostic

    ----- stderr -----
    ");

    Ok(())
}

/// `bivariant-private-attributes` is resolved per module: the module that *declares* a class
/// governs how its variance is inferred, and consumers see the result regardless of their own
/// setting.
#[test]
fn bivariant_private_attributes_is_per_module() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [tool.ty.environment]
            python-version = "3.13"

            [tool.ty.analysis]
            bivariant-private-attributes = false

            [[tool.ty.overrides]]
            include = ["bivariant/**"]

            [tool.ty.overrides.analysis]
            bivariant-private-attributes = true
            "#,
        ),
        (
            "bivariant/lib.py",
            r#"
            class Bivariant[T]:
                _x: T
            "#,
        ),
        (
            "covariant/lib.py",
            r#"
            class Covariant[T]:
                _x: T
            "#,
        ),
        (
            "covariant/main.py",
            r#"
            from bivariant.lib import Bivariant

            class A: ...
            class B(A): ...

            # `Bivariant` is declared in a bivariant module, so it is bivariant even here
            widened: Bivariant[A] = Bivariant[B]()
            narrowed: Bivariant[B] = Bivariant[A]()
            "#,
        ),
        (
            "bivariant/main.py",
            r#"
            from covariant.lib import Covariant

            class A: ...
            class B(A): ...

            # `Covariant` is declared in a covariant module, so it stays covariant even here
            widened: Covariant[A] = Covariant[B]()
            narrowed: Covariant[B] = Covariant[A]()
            "#,
        ),
    ])?;

    assert_cmd_snapshot!(case.command(), @"
    success: false
    exit_code: 1
    ----- stdout -----
    error[invalid-assignment]: Object of type `Covariant[A]` is not assignable to `Covariant[B]`
     --> bivariant/main.py:9:26
      |
    9 | narrowed: Covariant[B] = Covariant[A]()
      |           ------------   ^^^^^^^^^^^^^^ Incompatible value of type `Covariant[A]`
      |           |
      |           Declared type

    Found 1 diagnostic

    ----- stderr -----
    ");

    Ok(())
}

/// A class name that could not name a class is a configuration error, not a silent no-op.
#[test]
fn overlapping_condition_exempt_types_rejects_a_malformed_name() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "ty.toml",
            r#"
            [analysis]
            overlapping-condition-exempt-types = ["int", "list[int]"]
            "#,
        ),
        (
            "test.py",
            r#"
            def f(a: str | None):
                if not a:
                    ...
            "#,
        ),
    ])?;

    assert_cmd_snapshot!(case.command(), @r#"
    success: false
    exit_code: 2
    ----- stdout -----

    ----- stderr -----
    by failed
      Cause: error[invalid-class-name]: Invalid class name
     --> ty.toml:3:46
      |
    2 | [analysis]
    3 | overlapping-condition-exempt-types = ["int", "list[int]"]
      |                                              ^^^^^^^^^^^ Expected a bare or qualified class name, such as `int` or `decimal.Decimal`
    "#);

    Ok(())
}

/// A well-formed name that resolves to nothing is not an error; it just never matches — which the
/// surviving `overlapping-condition` warning is the proof of.
#[test]
fn overlapping_condition_exempt_types_accepts_an_unresolvable_name() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "ty.toml",
            r#"
            [analysis]
            overlapping-condition-exempt-types = ["nowhere.Nothing"]
            "#,
        ),
        (
            "test.py",
            r#"
            from typing import Literal

            def f(a: str | Literal[False]):
                if not a:
                    ...
            "#,
        ),
    ])?;

    assert_cmd_snapshot!(case.command(), @"
    success: false
    exit_code: 1
    ----- stdout -----
    warning[overlapping-condition]: This condition does not distinguish between `str & ~AlwaysTruthy` and `Literal[False]`
     --> test.py:5:8
      |
    5 |     if not a:
      |        ^^^^^
    info: `str | Literal[False]` is tested for falsiness
    help: Compare against the specific value instead of testing truthiness

    Found 1 diagnostic

    ----- stderr -----
    ");

    Ok(())
}

/// The option name reaches the diagnostic, so the report names the setting that was wrong.
#[test]
fn implicit_object_repr_report_types_rejects_a_malformed_name() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "ty.toml",
            r#"
            [analysis]
            implicit-object-repr-report-types = ["types.FunctionType", "not a class"]
            "#,
        ),
        ("test.py", "print(1)\n"),
    ])?;

    assert_cmd_snapshot!(case.command(), @r#"
    success: false
    exit_code: 2
    ----- stdout -----

    ----- stderr -----
    by failed
      Cause: error[invalid-class-name]: Invalid class name
     --> ty.toml:3:60
      |
    2 | [analysis]
    3 | implicit-object-repr-report-types = ["types.FunctionType", "not a class"]
      |                                                            ^^^^^^^^^^^^^ Expected a bare or qualified class name, such as `int` or `decimal.Decimal`
    "#);

    Ok(())
}

/// Exempting a class silences the report the defaults would otherwise produce.
#[test]
fn implicit_object_repr_exempt_types_silences_a_default() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "ty.toml",
            r#"
            [analysis]
            implicit-object-repr-exempt-types = ["types.FunctionType"]
            "#,
        ),
        (
            // no `-> None`: a bodyless `def` already returns `None` without it, and writing it
            // would draw `redundant-return-annotation` into a snapshot about rendering
            "test.py",
            r#"
            def f(): ...

            print(f)
            print(int)
            "#,
        ),
    ])?;

    assert_cmd_snapshot!(case.command(), @"
    success: false
    exit_code: 1
    ----- stdout -----
    warning[implicit-object-repr]: `type` has no `__str__` or `__repr__` of its own
     --> test.py:5:7
      |
    5 | print(int)
      |       ^^^
    info: nothing in its hierarchy defines one, so the output is the interpreter's default, which identifies the class rather than the value

    Found 1 diagnostic

    ----- stderr -----
    ");

    Ok(())
}

/// `redundant-return-annotation` is on by default, but only reports where dropping the annotation
/// would have left the return type alone.
#[test]
fn redundant_return_annotation_is_gated_on_return_type_inference() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [tool.ty.environment]
            python-version = "3.13"

            # inference is on by default, so the gradual half has to say it is off. `sound-types`
            # recovers the same return type from the other side, so it has to be off too
            [tool.ty.analysis]
            return-type-inference = "never"
            sound-types = false

            [[tool.ty.overrides]]
            include = ["inferred/**"]

            [tool.ty.overrides.analysis]
            return-type-inference = "always"
            "#,
        ),
        (
            "inferred/lib.py",
            r#"
            def f() -> None:
                print("hi")

            def raises() -> None:
                raise ValueError
            "#,
        ),
        // a first-party stub in a module that infers return types is reported too: a bodyless
        // `def` would return `None` on its own
        (
            "inferred/stub.pyi",
            r#"
            def s() -> None: ...
            "#,
        ),
        (
            "gradual/lib.py",
            r#"
            def g() -> None:
                print("hi")
            "#,
        ),
    ])?;

    assert_cmd_snapshot!(case.command(), @"
    success: false
    exit_code: 1
    ----- stdout -----
    warning[redundant-return-annotation]: Redundant `-> None` return annotation
     --> inferred/lib.py:2:12
      |
    2 | def f() -> None:
      |            ^^^^
    info: a `def` that leaves out its return type already returns `None`
    help: Remove the annotation

    warning[redundant-return-annotation]: Redundant `-> None` return annotation
     --> inferred/stub.pyi:2:12
      |
    2 | def s() -> None: ...
      |            ^^^^
    info: a `def` that leaves out its return type already returns `None`
    help: Remove the annotation

    Found 2 diagnostics

    ----- stderr -----
    ");

    Ok(())
}

#[test]
fn overrides_report_each_invalid_module_glob_once() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "ty.toml",
            r#"
            [[overrides]]
            include = ["*.py"]
            [overrides.analysis]
            allowed-unresolved-imports = ["foo**", "bar**"]

            [[overrides]]
            include = ["main.py"]
            [overrides.analysis]
            allowed-unresolved-imports = ["foo**"]
            "#,
        ),
        ("main.py", "pass"),
    ])?;

    assert_cmd_snapshot!(case.command().args(["--output-format=concise", "main.py"]), @"
    success: false
    exit_code: 1
    ----- stdout -----
    ty.toml:5:31: warning[invalid-glob] Invalid glob pattern ``**` can only appear as a complete component (e.g., `foo.**` or `**.bar`), not combined with other text like `foo**``
    ty.toml:5:40: warning[invalid-glob] Invalid glob pattern ``**` can only appear as a complete component (e.g., `foo.**` or `**.bar`), not combined with other text like `bar**``
    ty.toml:10:31: warning[invalid-glob] Invalid glob pattern ``**` can only appear as a complete component (e.g., `foo.**` or `**.bar`), not combined with other text like `foo**``
    Found 3 diagnostics

    ----- stderr -----
    ");
    Ok(())
}

/// An entry of `ignorable-return-value` that is not a dotted name is rejected with the
/// configuration
#[test]
fn ignorable_return_value_rejects_a_malformed_name() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "ty.toml",
            r#"
            [analysis]
            ignorable-return-value = ["requests.post", "requests post"]
            "#,
        ),
        ("test.py", "print(1)\n"),
    ])?;

    assert_cmd_snapshot!(case.command(), @r#"
    success: false
    exit_code: 2
    ----- stdout -----

    ----- stderr -----
    by failed
      Cause: error[invalid-declaration-name]: Invalid declaration name
     --> ty.toml:3:44
      |
    2 | [analysis]
    3 | ignorable-return-value = ["requests.post", "requests post"]
      |                                            ^^^^^^^^^^^^^^^ Expected the dotted name of a module, class or function, such as `requests.post`
    "#);

    Ok(())
}

/// An entry that names no module, class or function is reported, as it marks nothing, and the
/// check goes on without it
#[test]
fn return_value_markers_report_an_unresolvable_name() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "ty.toml",
            r#"
            [rules]
            unused-return-value = "warn"

            [analysis]
            ignorable-return-value = ["subprocess.check_output", "subprocess.nothing"]
            must-use-return-value = ["nowhere"]
            "#,
        ),
        (
            "test.py",
            r#"
            import subprocess

            subprocess.check_output(["ls"])
            "#,
        ),
    ])?;

    assert_cmd_snapshot!(case.command(), @r#"
    success: false
    exit_code: 1
    ----- stdout -----
    warning[unresolved-declaration-name]: `subprocess.nothing` names no module, class or function
     --> ty.toml:6:54
      |
    6 | ignorable-return-value = ["subprocess.check_output", "subprocess.nothing"]
      |                                                      ^^^^^^^^^^^^^^^^^^^^

    warning[unresolved-declaration-name]: `nowhere` names no module, class or function
     --> ty.toml:7:26
      |
    7 | must-use-return-value = ["nowhere"]
      |                          ^^^^^^^^^

    Found 2 diagnostics

    ----- stderr -----
    "#);

    Ok(())
}
