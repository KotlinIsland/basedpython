//! *Optimize imports*: a module's imports sorted, without the ones nothing uses
//!
//! for a `.by` file it takes both tools. whether an import there is used can depend on the
//! extensions its module declares, which only types tell, so ruff's `F401` leaves the file to
//! `unused-import`, and ruff's own *Optimize imports* only sorts it. this removes what
//! `unused-import` has a fix for and sorts what is left as ruff does, with ruff's configuration,
//! as one edit: an editor that asked for the two separately would have the second answered for
//! text the first had changed

use ruff_db::source::source_text;
use ruff_diagnostics::Edit;
use ruff_text_size::{Ranged, TextRange, TextSize};
use ty_project::Db;
use ty_python_core::ProgramFile;
use ty_python_semantic::unused_import_removals;

use crate::import_order::ModuleImports;

/// the edit that optimizes the imports of `file`, or `None` where there is nothing to change. a
/// file that is not basedpython has none: ruff answers for it alone
pub fn optimize_imports(db: &dyn Db, file: ProgramFile<'_>) -> Option<Edit> {
    let source_file = file.file(db);
    let source_type = source_file.source_type(db);
    if !source_type.is_basedpython() {
        return None;
    }
    let source = source_text(db, source_file);
    let source = source.as_str();

    let root = db.project().root(db);
    // a file that is not on disk is configured as a new one in the project's root would be
    let path = source_file
        .path(db)
        .as_system_path()
        .map_or_else(|| root.join("untitled.by"), ToOwned::to_owned);
    let imports = ModuleImports::new(
        db.system(),
        db.project().metadata(db),
        path.as_std_path(),
        root.as_std_path(),
    );

    // sorting puts a required import that is missing back, but not in an empty module, and not
    // with the comment it had
    let removals = unused_import_removals(db, file, &|qualified_name, bound_name| {
        imports
            .as_ref()
            .is_some_and(|imports| imports.requires(qualified_name, bound_name))
    });
    let mut optimized = String::with_capacity(source.len());
    let mut copied = 0;
    for edit in &removals {
        let range = edit.range().to_std_range();
        optimized.push_str(&source[copied..range.start]);
        optimized.push_str(edit.content().unwrap_or_default());
        copied = range.end;
    }
    optimized.push_str(&source[copied..]);

    if let Some(sorted) = imports.and_then(|imports| imports.sorted(&optimized, source_type)) {
        optimized = sorted;
    }

    changed_lines(source, &optimized)
}

/// the edit that makes `source` into `modified`, of the lines from the first that differs to the
/// last, or `None` where they are the same
fn changed_lines(source: &str, modified: &str) -> Option<Edit> {
    if source == modified {
        return None;
    }
    let same_length = |(line, _): (&str, &str)| line.len();
    let prefix: usize = source
        .split_inclusive('\n')
        .zip(modified.split_inclusive('\n'))
        .take_while(|(line, modified)| line == modified)
        .map(same_length)
        .sum();
    let (source, modified) = (&source[prefix..], &modified[prefix..]);
    let suffix: usize = source
        .split_inclusive('\n')
        .rev()
        .zip(modified.split_inclusive('\n').rev())
        .take_while(|(line, modified)| line == modified)
        .map(same_length)
        .sum();
    let start = TextSize::try_from(prefix).ok()?;
    let range = TextRange::at(start, TextSize::of(&source[..source.len() - suffix]));
    let content = &modified[..modified.len() - suffix];
    Some(if content.is_empty() {
        Edit::range_deletion(range)
    } else {
        Edit::range_replacement(content.to_string(), range)
    })
}
