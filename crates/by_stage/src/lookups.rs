//! what a database looked up, spelled so that a later process can tell whether each path still
//! holds what it held
//!
//! a computation reads nothing of the file system but the paths its database looked up: a file's
//! text, a directory's names, or that nothing is there, which is how a module the search paths do
//! not hold, or one a workspace module would shadow, is looked up. so while every path the
//! database looked up holds what it held, and the database was made as it was, computing again
//! finds what the computation found
//!
//! a path is spelled as the digest of a file's text, the digest of a directory's entries, or
//! `nothing`

use std::path::{Path, PathBuf};

use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use ruff_db::files::File;
use ruff_db::source::source_text;
use ruff_db::system::{FileType, System, SystemPath};
use sha2::{Digest, Sha256};

use crate::sourcemap::content_digest;

/// every path `db` looked up, with what it found there, as [`found_by`] spells it. `None` where
/// any of them was read as something no other process can read it as: see [`found_by`]
pub fn looked_up(db: &dyn ruff_db::Db) -> Option<Vec<(PathBuf, String)>> {
    db.files()
        .system_files()
        .into_iter()
        .map(|file| found_by(db, file))
        .collect()
}

/// what `db` found at the path `file` was looked up by, spelled as [`found_in`] spells what is
/// there: the digest of a file's text, the names in a directory, or nothing. `None` for a file
/// whose text could not be read, and for a notebook, whose text is not the file's
fn found_by(db: &dyn ruff_db::Db, file: File) -> Option<(PathBuf, String)> {
    let path = file.path(db).as_system_path()?;
    let found = if let Ok(listing) = ruff_db::files::directory_listing(db, path) {
        listing_digest(
            listing
                .iter()
                .map(|(name, file_type)| (name.to_owned(), file_type)),
        )
    } else if file.exists(db) {
        let text = source_text(db, file);
        if text.read_error().is_some() || text.is_notebook() {
            return None;
        }
        format!("file {}", content_digest(text.as_str().as_bytes()))
    } else {
        "nothing".to_owned()
    };
    Some((path.as_std_path().to_path_buf(), found))
}

/// what is at `path` as `system` reads it now, spelled as [`found_by`] spells it, or `None` when
/// it cannot be read
pub(crate) fn found_in(system: &dyn System, path: &Path) -> Option<String> {
    let path = SystemPath::from_std_path(path)?;
    match system.path_metadata(path) {
        Ok(metadata) if metadata.file_type().is_directory() => {
            let mut entries = Vec::new();
            for entry in system.read_directory(path).ok()? {
                let entry = entry.ok()?;
                let file_type = entry.file_type();
                entries.push((entry.into_path().file_name()?.to_owned(), file_type));
            }
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Some(listing_digest(entries.into_iter()))
        }
        Ok(_) => Some(format!(
            "file {}",
            content_digest(system.read_to_string(path).ok()?.as_bytes())
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some("nothing".to_owned()),
        Err(_) => None,
    }
}

/// whether every one of `lookups` holds what it held, as `system` reads it now
pub fn all_hold(lookups: &[(PathBuf, String)], system: &dyn System) -> bool {
    lookups
        .par_iter()
        .all(|(path, found)| found_in(system, path).as_deref() == Some(found.as_str()))
}

/// a directory's entries, as [`found_by`] and [`found_in`] spell them
fn listing_digest(entries: impl Iterator<Item = (String, FileType)>) -> String {
    let mut digest = Sha256::new();
    for (name, file_type) in entries {
        let kind = match file_type {
            FileType::File => b'f',
            FileType::Directory => b'd',
            FileType::Symlink => b'l',
        };
        digest.update(name.as_bytes());
        digest.update([0, kind, 0]);
    }
    format!("directory {:x}", digest.finalize())
}

#[cfg(test)]
mod tests {
    use ruff_db::Db as _;
    use ruff_db::system::{DbWithWritableSystem as _, OsSystem, SystemPathBuf};
    use ty_project::{ProjectDatabase, ProjectMetadata};

    use super::*;

    fn database(root: &SystemPath) -> ProjectDatabase {
        let system = OsSystem::new(root);
        let metadata = ProjectMetadata::discover(root, &system).expect("the project is found");
        ProjectDatabase::use_defaults(metadata, system)
    }

    /// a file, a directory and a path holding nothing are each spelled as the database found them
    /// and as the file system holds them, alike
    #[test]
    fn what_the_database_found_is_what_the_file_system_holds() {
        let dir = tempfile::tempdir().unwrap();
        let root = SystemPathBuf::from_path_buf(dir.path().canonicalize().unwrap()).unwrap();
        let mut db = database(&root);
        db.write_file(root.join("a.py"), "x = 1\n").unwrap();
        let file = ruff_db::files::system_path_to_file(&db, root.join("a.py")).unwrap();
        let _ = ruff_db::files::directory_listing(&db, &root);
        let _ = ruff_db::files::system_path_to_file(&db, root.join("missing.py"));

        let lookups = looked_up(&db).unwrap();
        assert!(lookups.iter().any(|(path, _)| path == root.as_std_path()));
        assert!(lookups.iter().any(|(_, found)| found == "nothing"));
        assert!(found_by(&db, file).is_some());
        assert!(all_hold(&lookups, db.system()));

        std::fs::write(root.join("missing.py").as_std_path(), "").unwrap();
        assert!(!all_hold(&lookups, db.system()));
    }
}
