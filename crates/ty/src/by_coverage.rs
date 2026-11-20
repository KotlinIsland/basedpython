//! `by run --coverage`: what a run executed, as an LCOV report against the files
//! the project is written in.
//!
//! The measuring happens in the program's own process, where coverage.py runs:
//! the runner measures the program, moves each transpiled module's lines to its
//! `.by` through the sourcemap it already holds, and writes what it found as JSON
//! (see `_write_coverage` in the runner). A `.py` of the project runs where it is,
//! and the report is finished here: what ran out of by's own directory in the run
//! cache, the runner and the runtime among it, belongs to no project and is left
//! out.
//!
//! LCOV because it is the format the tools that read coverage share: an editor's
//! gutter, `genhtml`, a CI service. Each line is reported as run once or not at
//! all, since coverage.py records whether a line ran rather than how often.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::Deserialize;

/// What the runner measured, keyed by the path it ran as.
#[derive(Debug, Deserialize)]
struct Measured {
    files: BTreeMap<String, Lines>,
}

#[derive(Debug, Default, Deserialize)]
struct Lines {
    /// every line that holds the start of a statement
    statements: Vec<u32>,
    /// the statement lines that ran
    executed: Vec<u32>,
}

/// One file's lines in the report.
#[derive(Debug, Default, PartialEq, Eq)]
struct Covered {
    statements: BTreeSet<u32>,
    executed: BTreeSet<u32>,
}

/// Turn the runner's measurement at `measured` into an LCOV report at `report`.
///
/// `own` is the directory of by's own the program ran out of, the project's part of
/// the run cache.
pub(crate) fn write_report(measured: &Path, report: &Path, own: &Path) -> anyhow::Result<()> {
    let text = fs::read_to_string(measured)
        .with_context(|| format!("could not read {}", measured.display()))?;
    let measured: Measured = serde_json::from_str(&text)
        .with_context(|| format!("could not parse {}", measured.display()))?;
    // python reports a file under its real path, and a directory can be reached
    // through a symlink, as one in a temporary directory on macos is, so the
    // directory is recognised either way
    let own: Vec<PathBuf> = std::iter::once(own.to_path_buf())
        .chain(dunce::canonicalize(own).ok())
        .collect();
    let covered = project_files(measured, &own);
    if let Some(parent) = report
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    fs::write(report, render_lcov(&covered))
        .with_context(|| format!("could not write {}", report.display()))
}

/// The measurement without what ran out of `own`, by's own directory: the runner,
/// the sourcemap and the runtime's helpers, and a transpiled module, whose lines
/// were moved to its `.by` already.
fn project_files(measured: Measured, own: &[PathBuf]) -> BTreeMap<PathBuf, Covered> {
    let mut covered: BTreeMap<PathBuf, Covered> = BTreeMap::new();
    for (path, lines) in measured.files {
        let path = PathBuf::from(path);
        if own.iter().any(|own| path.starts_with(own)) {
            continue;
        }
        let entry = covered.entry(path).or_default();
        entry.statements.extend(&lines.statements);
        entry.statements.extend(&lines.executed);
        entry.executed.extend(lines.executed);
    }
    covered
}

/// `covered` as LCOV tracefile records, one per file.
fn render_lcov(covered: &BTreeMap<PathBuf, Covered>) -> String {
    let mut out = String::new();
    for (file, lines) in covered {
        let _ = writeln!(out, "TN:");
        let _ = writeln!(out, "SF:{}", file.display());
        for line in &lines.statements {
            let hits = u32::from(lines.executed.contains(line));
            let _ = writeln!(out, "DA:{line},{hits}");
        }
        let _ = writeln!(out, "LF:{}", lines.statements.len());
        let _ = writeln!(out, "LH:{}", lines.executed.len());
        let _ = writeln!(out, "end_of_record");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measured(json: &str) -> Measured {
        serde_json::from_str(json).expect("valid measurement")
    }

    #[test]
    fn a_file_outside_by_s_own_directory_is_reported_where_it_ran() {
        let covered = project_files(
            measured(r#"{"files": {"/p/main.by": {"statements": [1, 2, 4], "executed": [1, 4]}}}"#),
            &[PathBuf::from("/tmp/run")],
        );
        assert_eq!(
            render_lcov(&covered),
            "TN:\nSF:/p/main.by\nDA:1,1\nDA:2,0\nDA:4,1\nLF:3\nLH:2\nend_of_record\n"
        );
    }

    /// the runner and the sourcemap are `by run`'s, not the project's
    #[test]
    fn a_file_of_by_s_own_is_left_out() {
        let covered = project_files(
            measured(
                r#"{"files": {"/tmp/run/_by_runner.py": {"statements": [1], "executed": [1]}}}"#,
            ),
            &[PathBuf::from("/tmp/run")],
        );
        assert!(covered.is_empty(), "{covered:?}");
    }
}
