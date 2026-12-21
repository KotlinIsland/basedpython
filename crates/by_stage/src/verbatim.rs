//! Everything the transpiler did not produce.
//!
//! This is what makes the output a project rather than a heap of transpiled
//! modules: a hand-written `.py` sibling, a `py.typed`, a template, a fixture —
//! all of it lands in the same relative place, so the output imports and reads
//! data exactly the way the source tree does.
//!
//! The walk is a single implementation because two callers need to agree about
//! its result. The build copies what it finds; the language server's single-file
//! re-stage asks whether one path is in it, and where that path landed. A
//! re-stage that answered from a predicate written a second time could say yes
//! about a file the build never copied, and the plugin would then write a module
//! into the tree that the build's manifest does not know about — one the next
//! build silently leaves behind.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use ruff_db::system::SystemPath;
use ty_module_resolver::BuildInput;
use ty_project::build_output::leaves_out;
use ty_project::{Db, ProjectDatabase};
use walkdir::WalkDir;

use crate::staging::{Placement, Staging, TreeLayout, laid_out_destination};

/// One file carried into the output unchanged.
struct Verbatim {
    /// where it lands, relative to the output root
    relative: PathBuf,
    /// the file it is copied from
    source: PathBuf,
}

/// Every file the build carries over untouched, in walk order.
///
/// `out` is where the tree is being written, so that an output directory inside
/// the project is not an input to itself.
fn verbatim_files(
    db: &ProjectDatabase,
    layout: TreeLayout,
    root: &Path,
    roots: &[PathBuf],
    out: &Path,
) -> Vec<Verbatim> {
    let project = db.project();
    let build = project.settings(db).build();

    let mut found = Vec::new();
    for entry in WalkDir::new(root)
        .into_iter()
        .filter_entry(|entry| {
            // the output tree is not an input to itself, wherever `--out` put it. one a build
            // finished carries a manifest, which `leaves_out` turns away with any other build's
            // output; this is for the one this run was told to write to, which may not have one
            // yet
            if entry.path() == out {
                return false;
            }
            // the root is exempt from what turns a directory away: a manifest there would
            // otherwise carry nothing over at all
            if entry.depth() == 0 || !entry.file_type().is_dir() {
                return true;
            }
            // a directory the build leaves out by a rule, the one the tree python imports from is
            // worked out with too, or one `build.exclude` leaves out, which holds no file this
            // walk carries over, though it can hold sources the build transpiles
            SystemPath::from_std_path(entry.path()).is_none_or(|path| {
                !leaves_out(db, project, path, BuildInput::Directory)
                    && build.is_directory_included(path)
            })
        })
        .filter_map(Result::ok)
    {
        let path = entry.path();
        if entry.path_is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let extension = path.extension().and_then(OsStr::to_str);
        // a `.by` is an input, and it is carried over only to be read by a
        // downstream basedpython project — never for python to import
        if matches!(extension, Some("by" | "byi")) && !build.sources() {
            continue;
        }
        let Some(system_path) = SystemPath::from_std_path(path) else {
            continue;
        };
        if leaves_out(db, project, system_path, BuildInput::File) {
            continue;
        }
        found.push(Verbatim {
            relative: laid_out_destination(layout, roots, root, path),
            source: path.to_path_buf(),
        });
    }
    found
}

/// Carry every file the transpiler did not produce into the output tree.
pub fn stage_verbatim(
    db: &ProjectDatabase,
    root: &Path,
    roots: &[PathBuf],
    staging: &mut Staging,
) -> anyhow::Result<()> {
    let out = staging.out().to_path_buf();
    for file in verbatim_files(db, staging.layout(), root, roots, &out) {
        staging.copy(&file.relative, &file.source)?;
    }
    Ok(())
}

/// where a file the build carries over unchanged lands in a tree
pub(crate) enum VerbatimDestination {
    /// at this path, relative to the tree
    At(PathBuf),
    /// nowhere: the build reads it, but the tree has no place for it ([`Placement`])
    NoPlace,
}

/// Where `path` lands in a tree placed as `placement` says, if the build carries it
/// over unchanged.
///
/// `None` when the build does not read this file at all — it is excluded, it is
/// a `.by` in a build that does not ship sources, it is outside the project. A
/// caller asking about a file it means to re-stage has to treat that, and a file
/// the tree has no place for, as a refusal: a path the build never wrote is not a
/// slot in the tree.
pub(crate) fn verbatim_destination(
    db: &ProjectDatabase,
    placement: &Placement,
    root: &Path,
    roots: &[PathBuf],
    out: &Path,
    path: &Path,
) -> Option<VerbatimDestination> {
    let wanted = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let file = verbatim_files(db, placement.layout(), root, roots, out)
        .into_iter()
        .find(|file| {
            file.source == wanted
                || dunce::canonicalize(&file.source).is_ok_and(|source| source == wanted)
        })?;
    Some(if placement.lays_out(&file.relative, &file.source) {
        VerbatimDestination::At(file.relative)
    } else {
        VerbatimDestination::NoPlace
    })
}
