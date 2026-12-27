//! the commands of `by` that are other tools' command lines: `lint`, `format`, `ruff` and `ty`

use std::process::Command;

use crate::CliTest;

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
