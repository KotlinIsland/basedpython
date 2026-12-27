//! the commands of `by` that are other tools' command lines: `lint`, `format`, `ruff` and `ty`

use std::process::Command;

use crate::CliTest;
use crate::common::user_config_directory_env_var;

/// `by` run in `case` with `arguments`
fn by(case: &CliTest, arguments: &[&str]) -> Command {
    let mut arguments = arguments.iter();
    let subcommand = arguments.next().expect("a subcommand");
    let mut command = case.command_with_subcommand(subcommand);
    command.args(arguments);
    command
}

fn output(command: &mut Command) -> anyhow::Result<(Option<i32>, String)> {
    let output = command.output()?;
    let mut text = String::from_utf8(output.stdout)?;
    text.push_str(&String::from_utf8(output.stderr)?);
    Ok((output.status.code(), text))
}

/// `by lint` exits as `ruff check` does: 1 for what it reports, 2 for arguments it can't take
#[test]
fn lint_reports_and_fixes() -> anyhow::Result<()> {
    let case = CliTest::with_file("bad.py", "import os\n")?;
    let lint = ["lint", "--no-cache", "--isolated", "--select", "F401"];

    let (code, text) = output(&mut by(&case, &lint))?;
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("F401"), "{text}");

    let (code, text) = output(by(&case, &lint).arg("--fix"))?;
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(std::fs::read_to_string(case.root().join("bad.py"))?, "");

    let (code, text) = output(&mut by(&case, &["lint", "--nope"]))?;
    assert_eq!(code, Some(2), "{text}");
    Ok(())
}

#[test]
fn format_writes_the_file() -> anyhow::Result<()> {
    let case = CliTest::with_file("a.by", "let x=[1,2]\n")?;
    let format = ["format", "--no-cache", "--isolated"];

    let (code, text) = output(by(&case, &format).arg("--check"))?;
    assert_eq!(code, Some(1), "{text}");

    let (code, text) = output(&mut by(&case, &format))?;
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(
        std::fs::read_to_string(case.root().join("a.by"))?,
        "let x = [1, 2]\n"
    );
    Ok(())
}

/// `by ruff` takes every argument itself, `--help` and `--version` among them
#[test]
fn ruff_has_its_own_command_line() -> anyhow::Result<()> {
    let case = CliTest::with_file("bad.py", "import os\n")?;

    let (code, text) = output(&mut by(&case, &["ruff", "--version"]))?;
    assert_eq!(code, Some(0), "{text}");
    assert!(text.starts_with("ruff "), "{text}");

    let (_, text) = output(&mut by(&case, &["ruff", "check", "--help"]))?;
    assert!(text.contains("Usage: by ruff check"), "{text}");

    let (code, text) = output(&mut by(
        &case,
        &["ruff", "check", "--no-cache", "--isolated", "--select=F401"],
    ))?;
    assert_eq!(code, Some(1), "{text}");
    Ok(())
}

/// `by ty check` uses ty's defaults, even in a project that configures basedpython's
#[test]
fn ty_has_its_own_defaults() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        ("a.by", "import os\n"),
        ("ty.toml", "type-checking-preset = \"strict\"\n"),
    ])?;

    let (code, text) = output(&mut by(&case, &["check"]))?;
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("unused-import"), "{text}");

    let (code, text) = output(&mut by(&case, &["ty", "check"]))?;
    assert_eq!(code, Some(0), "{text}");

    let (code, text) = output(&mut by(&case, &["ty", "transpile"]))?;
    assert_eq!(code, Some(2), "`transpile` is no command of ty: {text}");
    Ok(())
}

/// a link to `by` named `ruff` or `ty` is that tool
#[cfg(unix)]
#[test]
fn a_link_named_after_a_tool_runs_it() -> anyhow::Result<()> {
    let case = CliTest::with_file("a.py", "")?;
    let executable = case.command().get_program().to_owned();
    for tool in ["ruff", "ty"] {
        let link = case.root().join(tool);
        std::os::unix::fs::symlink(&executable, &link)?;
        let (code, text) = output(Command::new(&link).arg("--version"))?;
        assert_eq!(code, Some(0), "{text}");
        assert!(text.starts_with(&format!("{tool} ")), "{text}");
    }
    Ok(())
}

/// `by ty` reads `[tool.ty]`, which `by` ignores beside `[tool.basedpython]`
#[test]
fn ty_reads_its_own_table() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        ("a.py", "4 / 0\n"),
        (
            "pyproject.toml",
            "[tool.basedpython.rules]\ndivision-by-zero = \"warn\"\n\
             [tool.ty.rules]\ndivision-by-zero = \"error\"\n",
        ),
    ])?;

    let (_, text) = output(&mut by(&case, &["check"]))?;
    assert!(text.contains("warning[division-by-zero]"), "{text}");
    let (_, text) = output(&mut by(&case, &["ty", "check"]))?;
    assert!(text.contains("error[division-by-zero]"), "{text}");
    Ok(())
}

/// the codes `by lint` reports in `case`, as `file:code`, in order
fn lint_codes(case: &CliTest, arguments: &[&str]) -> anyhow::Result<Vec<String>> {
    let lint = ["lint", "--no-cache", "--output-format", "concise"];
    let output = by(case, &lint).args(arguments).output()?;
    let mut codes: Vec<String> = String::from_utf8(output.stdout)?
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(4, ':');
            let file = parts.next()?.replace('\\', "/");
            let code = parts.nth(2)?.split_whitespace().next()?;
            Some(format!("{file}:{code}"))
        })
        .collect();
    codes.sort();
    Ok(codes)
}

/// `[tool.basedpython]` configures the linter and the formatter, and an override changes what it
/// says for the files it is for
#[test]
fn basedpython_configures_the_linter_and_the_formatter() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [tool.basedpython.src]
            exclude = ["generated"]

            [tool.basedpython.lint]
            select = ["F401"]

            [tool.basedpython.format]
            quote-style = "single"

            [[tool.basedpython.overrides]]
            include = ["tests/**"]

            [tool.basedpython.overrides.lint]
            extend-select = ["S101"]

            [tool.basedpython.overrides.format]
            quote-style = "double"

            [[tool.basedpython.overrides]]
            include = ["tests/unit/**"]

            [tool.basedpython.overrides.lint]
            ignore = ["F401"]
            "#,
        ),
        ("a.py", "import os\nassert \"a\"\n"),
        ("generated/a.py", "import os\nassert \"a\"\n"),
        ("tests/a.py", "import os\nassert 'a'\n"),
        ("tests/unit/a.py", "import os\nassert 'a'\n"),
    ])?;

    assert_eq!(
        lint_codes(&case, &[])?,
        [
            "a.py:F401",
            "tests/a.py:F401",
            "tests/a.py:S101",
            "tests/unit/a.py:S101"
        ]
    );
    // the command line wins over the project and its overrides
    assert_eq!(
        lint_codes(&case, &["--select", "S101"])?,
        ["a.py:S101", "tests/a.py:S101", "tests/unit/a.py:S101"]
    );
    // a file named on the command line is linted, unless it is said not to be
    assert_eq!(
        lint_codes(&case, &["generated/a.py"])?,
        ["generated/a.py:F401"]
    );
    assert!(lint_codes(&case, &["--force-exclude", "generated/a.py"])?.is_empty());

    let (code, text) = output(&mut by(&case, &["format", "--no-cache"]))?;
    assert_eq!(code, Some(0), "{text}");
    for (file, written) in [
        ("a.py", "'a'"),
        ("generated/a.py", "\"a\""),
        ("tests/a.py", "\"a\""),
        ("tests/unit/a.py", "\"a\""),
    ] {
        let text = std::fs::read_to_string(case.root().join(file))?;
        assert!(text.contains(written), "{file}: {text}");
    }
    Ok(())
}

/// what an override sets is seen by a run that finds the results of an earlier one
#[test]
fn cached_results_are_of_the_same_overrides() -> anyhow::Result<()> {
    let configuration = |rule: &str| {
        format!(
            "[lint]\nselect = [\"F401\"]\n[[overrides]]\ninclude = [\"tests/**\"]\n\
            [overrides.lint]\nselect = [\"{rule}\"]\n"
        )
    };
    let case = CliTest::with_files([
        ("basedpython.toml", configuration("F401").as_str()),
        ("tests/a.py", "import os\nassert 'a'\n"),
    ])?;
    let lint = ["lint", "--output-format", "concise"];

    let (_, text) = output(&mut by(&case, &lint))?;
    assert!(text.contains("F401") && !text.contains("S101"), "{text}");
    case.write_file("basedpython.toml", &configuration("S101"))?;
    let (_, text) = output(&mut by(&case, &lint))?;
    assert!(text.contains("S101") && !text.contains("F401"), "{text}");
    Ok(())
}

/// where basedpython's configuration is, ruff's is ignored whole, a mistake in it too. `by ruff`
/// reads ruff's
#[test]
fn ruffs_configuration_is_read_without_basedpythons() -> anyhow::Result<()> {
    let ruff = "[tool.ruff.lint]\nselect = [\"S101\"]\n";
    let case = CliTest::with_files([
        ("pyproject.toml", ruff),
        ("a.py", "import os\nassert 'a'\n"),
    ])?;
    assert_eq!(lint_codes(&case, &[])?, ["a.py:S101"]);

    // ty's configures no linter
    case.write_file("ty.toml", "[lint]\nselect = [\"F401\"]\n")?;
    assert_eq!(lint_codes(&case, &[])?, ["a.py:S101"]);

    let basedpython = "[tool.basedpython.lint]\nselect = [\"F401\"]\n";
    let case = CliTest::with_files([
        ("pyproject.toml", format!("{ruff}{basedpython}").as_str()),
        ("a.py", "import os\nassert 'a'\n"),
    ])?;
    assert_eq!(lint_codes(&case, &[])?, ["a.py:F401"]);
    let (_, text) = output(&mut by(&case, &["lint", "--no-cache"]))?;
    assert!(text.contains("Ignoring ruff's configuration"), "{text}");
    let (_, text) = output(&mut by(&case, &["ruff", "check", "--no-cache"]))?;
    assert!(text.contains("S101") && !text.contains("F401"), "{text}");

    case.write_file(
        "pyproject.toml",
        &format!("{basedpython}[tool.ruff]\nline-length = \"long\"\n"),
    )?;
    let (_, text) = output(&mut by(&case, &["lint", "--no-cache"]))?;
    assert!(
        text.contains("F401") && text.contains("Ignoring ruff's configuration"),
        "{text}"
    );
    Ok(())
}

/// the file standard input is said to be decides its overrides, and `--config` names a
/// configuration of basedpython's as it does one of ruff's
#[test]
fn standard_input_and_a_named_configuration() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "basedpython.toml",
            "[format]\nquote-style = \"single\"\n[[overrides]]\ninclude = [\"tests/**\"]\n\
            [overrides.format]\nquote-style = \"double\"\n",
        ),
        (
            "other/basedpython.toml",
            "[format]\nquote-style = \"double\"\n",
        ),
        ("a.py", "x = 'a'\n"),
        ("tests/a.py", "x = 'a'\n"),
    ])?;
    let format = |arguments: &[&str]| -> anyhow::Result<String> {
        let input = std::fs::File::open(case.root().join("a.py"))?;
        let output = by(&case, &["format"])
            .args(arguments)
            .stdin(input)
            .output()?;
        Ok(String::from_utf8(output.stdout)?)
    };
    assert_eq!(format(&["--stdin-filename", "a.py"])?, "x = 'a'\n");
    assert_eq!(format(&["--stdin-filename", "tests/a.py"])?, "x = \"a\"\n");
    assert_eq!(
        format(&[
            "--stdin-filename",
            "a.py",
            "--config",
            "other/basedpython.toml"
        ])?,
        "x = \"a\"\n"
    );
    Ok(())
}

/// a mistake in an override is reported when no file is one it is for
#[test]
fn mistake_in_an_override_is_reported() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "basedpython.toml",
            "[[overrides]]\ninclude = [\"tests/**\"]\n[overrides.lint]\nselect = [\"NOPE1\"]\n",
        ),
        ("a.py", ""),
    ])?;
    let (code, text) = output(&mut by(&case, &["lint", "--no-cache"]))?;
    assert_eq!(code, Some(2), "{text}");
    assert!(
        text.contains("NOPE1") && text.contains("override"),
        "{text}"
    );
    Ok(())
}

/// an option on the command line that is the project's own value still decides the results of a
/// file an override is for, cached or not
#[test]
fn cached_results_are_of_the_same_command_line() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [tool.basedpython]
            line-length = 40

            [[tool.basedpython.overrides]]
            include = ["a.py"]
            line-length = 100
            "#,
        ),
        (
            "a.py",
            "x = [aaaaaaaaaaaaaaaaaa, bbbbbbbbbbbbbbbbbbbb, ccccc]\n",
        ),
    ])?;

    let (code, text) = output(&mut by(&case, &["format"]))?;
    assert_eq!(code, Some(0), "{text}");
    let (code, text) = output(&mut by(
        &case,
        &["format", "--line-length", "40", "--check"],
    ))?;
    assert_eq!(code, Some(1), "{text}");
    Ok(())
}

/// a script's `[tool.ruff]` is not read in a basedpython project, whether an override is for the
/// script or not, and a mistake in it is no error
#[test]
fn a_scripts_ruff_table_is_not_read() -> anyhow::Result<()> {
    let script = "# /// script\n# [tool.ruff.lint]\n# select = [\"E741\"]\n# nonsense = 1\n# ///\nimport os\nl = 1\n";
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [tool.basedpython.lint]
            select = ["F401"]

            [[tool.basedpython.overrides]]
            include = ["scripts/**"]
            line-length = 100
            "#,
        ),
        ("b.py", script),
        ("scripts/a.py", script),
    ])?;

    let (_, text) = output(&mut by(
        &case,
        &[
            "lint",
            "--no-cache",
            "--preview",
            "--output-format",
            "concise",
        ],
    ))?;
    assert_eq!(text.matches("unused-import").count(), 2, "{text}");
    assert!(!text.contains("ambiguous-variable-name"), "{text}");
    assert!(!text.contains("nonsense"), "{text}");
    Ok(())
}

/// a `[tool.basedpython]` is read over a `ty.toml` beside it, which may have mistakes
#[test]
fn basedpythons_table_is_read_over_a_ty_toml() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "pyproject.toml",
            r#"
            [tool.basedpython.lint]
            select = ["F401"]

            [tool.basedpython.rules]
            unresolved-reference = "ignore"
            "#,
        ),
        ("ty.toml", "bad = ["),
        ("a.py", "import os\nx\n"),
    ])?;

    assert_eq!(lint_codes(&case, &[])?, ["a.py:F401"]);
    let (code, text) = output(&mut by(&case, &["check"]))?;
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("ty.toml"), "{text}");
    Ok(())
}

/// from a directory above them, each project is linted with its own configuration
#[test]
fn projects_below_the_current_directory() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "one/pyproject.toml",
            r#"
            [tool.basedpython.lint]
            select = ["F401"]

            [[tool.basedpython.overrides]]
            include = ["tests/**"]

            [tool.basedpython.overrides.lint]
            extend-select = ["S101"]

            [tool.ruff.lint]
            select = ["E741"]
            "#,
        ),
        ("one/a.py", "import os\nl = 1\nassert l\n"),
        ("one/tests/a.py", "import os\nl = 1\nassert l\n"),
        ("two/ruff.toml", "lint.select = [\"E741\"]"),
        ("two/a.py", "import os\nl = 1\nassert l\n"),
    ])?;

    let expected = [
        "one/a.py:F401",
        "one/tests/a.py:F401",
        "one/tests/a.py:S101",
        "two/a.py:E741",
    ];
    assert_eq!(lint_codes(&case, &[])?, expected);
    assert_eq!(
        lint_codes(&case, &["one/a.py", "one/tests/a.py", "two/a.py"])?,
        expected
    );
    Ok(())
}

/// a file is linted with the configuration of the project closest above it, wherever the command
/// is run and however the file is given
#[test]
fn the_closest_project_configures_a_file() -> anyhow::Result<()> {
    const TEXT: &str = "import os\nl = 1\nassert l\n";
    let case = CliTest::with_files([
        (
            "outer/pyproject.toml",
            "[tool.basedpython.lint]\nselect = [\"F401\"]\n",
        ),
        ("outer/a.py", TEXT),
        // ruff's configuration of a directory in the project is ignored
        ("outer/ruffs/ruff.toml", "lint.select = [\"E741\"]\n"),
        ("outer/ruffs/a.py", TEXT),
        // a project of its own is not
        ("outer/own/basedpython.toml", "lint.select = [\"S101\"]\n"),
        ("outer/own/a.py", TEXT),
        // one configured for ty is a part of the project, unless ruff is configured there too
        ("outer/tys/ty.toml", ""),
        ("outer/tys/a.py", TEXT),
        ("outer/both/ty.toml", ""),
        ("outer/both/ruff.toml", "lint.select = [\"E741\"]\n"),
        ("outer/both/a.py", TEXT),
    ])?;
    let expected = [
        ("a.py", "F401"),
        ("both/a.py", "E741"),
        ("own/a.py", "S101"),
        ("ruffs/a.py", "F401"),
        ("tys/a.py", "F401"),
    ];

    for directory in [".", "outer", "outer/own", "outer/both"] {
        let lint = |arguments: &[&str]| {
            let mut command = by(&case, &["lint", "--no-cache", "--output-format", "concise"]);
            command
                .args(arguments)
                .current_dir(case.root().join(directory));
            command
        };
        for (file, code) in expected {
            let path = case.root().join("outer").join(file);
            let given = output(&mut lint(&[&path.to_string_lossy()]))?.1;
            let mut command = lint(&["--stdin-filename", &path.to_string_lossy(), "-"]);
            command.stdin(std::fs::File::open(&path)?);
            let piped = output(&mut command)?.1;
            for text in [given, piped] {
                let found: Vec<_> = ["F401", "E741", "S101"]
                    .into_iter()
                    .filter(|code| text.contains(&format!(" {code} ")))
                    .collect();
                assert_eq!(found, [code], "{file} from {directory}: {text}");
            }
        }
        let outer = case.root().join("outer");
        let text = output(&mut lint(&[&outer.to_string_lossy()]))?.1;
        for (code, count) in [("F401", 3), ("E741", 1), ("S101", 1)] {
            let found = text.matches(&format!(" {code} ")).count();
            assert_eq!(found, count, "{code} from {directory}: {text}");
        }
        assert_eq!(
            text.matches("Ignoring ruff's configuration").count(),
            1,
            "{text}"
        );
    }
    Ok(())
}

/// the user's own configuration applies where nothing else does, from anywhere in a project, and
/// to a project's configuration given by name
#[test]
fn the_users_own_configuration() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        ("plain/pyproject.toml", "[project]\nname = \"plain\"\n"),
        ("plain/src/a.py", "import os\nl = 1\n"),
        ("ruffs/ruff.toml", "lint.select = [\"E741\"]"),
        ("ruffs/a.py", "import os\nl = 1\n"),
        ("named/basedpython.toml", "line-length = 100\n"),
        ("named/a.py", "import os\nl = 1\n"),
    ])?;
    let config = case.user_config_directory();
    let user = config.join("basedpython/basedpython.toml");
    std::fs::create_dir_all(user.parent().expect("a parent"))?;
    std::fs::write(
        &user,
        "[[overrides]]\ninclude = [\"src/**\"]\nlint.select = [\"F401\"]\n[lint]\nselect = [\"F401\"]\n",
    )?;

    let lint = |directory: &str, arguments: &[&str]| {
        let mut command = by(&case, &["lint", "--no-cache", "--output-format", "concise"]);
        command
            .args(arguments)
            .current_dir(case.root().join(directory))
            .env(user_config_directory_env_var(), config.as_os_str());
        output(&mut command).map(|(_, text)| text)
    };
    for (directory, arguments) in [
        ("plain", &[][..]),
        ("plain/src", &[]),
        ("named", &["--config", "basedpython.toml"]),
    ] {
        let text = lint(directory, arguments)?;
        assert!(text.contains("F401"), "{directory}: {text}");
        assert!(!text.contains("E741"), "{directory}: {text}");
    }
    // ruff's configuration of a directory below is not replaced by the user's
    let text = lint(".", &["ruffs", "plain"])?;
    assert!(text.contains("E741"), "{text}");
    assert_eq!(text.matches("F401").count(), 1, "{text}");
    Ok(())
}

/// the linter reads the files `by check` does, whatever their names
#[test]
fn files_the_project_names_are_linted() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "basedpython.toml",
            "[src]\ninclude = [\"src\", \"tool\"]\n[lint]\nselect = [\"F401\"]\n",
        ),
        ("src/a.pyw", "import os\n"),
        ("src/notes", "import os\n"),
        ("tool", "import os\n"),
    ])?;
    assert_eq!(lint_codes(&case, &[])?, ["src/a.pyw:F401", "tool:F401"]);
    Ok(())
}

/// the linter leaves out the scripts `by check` does
#[test]
fn excluded_scripts_are_not_linted() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "basedpython.toml",
            "[src]\nexclude-scripts = true\n[lint]\nselect = [\"F401\"]\n",
        ),
        ("a.py", "import os\n"),
        ("script.py", "# /// script\n# ///\nimport os\n"),
    ])?;
    assert_eq!(lint_codes(&case, &[])?, ["a.py:F401"]);
    Ok(())
}
