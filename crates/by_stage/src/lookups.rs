//! what a database looked up, spelled so that a later process can tell whether each path still
//! holds what it held
//!
//! a computation over a database reads nothing of the file system but the paths the database
//! looked up: a file's text, a directory's names, or that nothing is there, which is how a module
//! the search paths do not hold, or one a workspace module would shadow, is looked up. so while
//! every path the database looked up holds what it held, and the database was made as it was,
//! computing again finds what the computation found. what is read around the database, as
//! discovering a project reads its configuration, is added as paths of its own, spelled by
//! `found_in`
//!
//! a path is spelled as the digest of a file's text, as where it leads and when it was written
//! for a file that cannot be read as text, as the python a type function runs on cannot, the
//! digest of a directory's entries, the digest of those whose names start with one of some
//! prefixes where only those were read, as pytest's search of every directory above a project
//! for `test*` directories reads them, or `nothing`

use std::path::{Path, PathBuf};

use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use ruff_db::file_revision::FileRevision;
use ruff_db::files::File;
use ruff_db::source::source_text;
use ruff_db::system::{FileType, System, SystemPath};
use sha2::{Digest, Sha256};

use crate::sourcemap::content_digest;

/// every path `db` looked up, with what it found there, as `found_by` spells it. `None` where
/// any of them was read as something no other process can read it as: see `found_by`
pub fn looked_up(db: &dyn ruff_db::Db) -> Option<Vec<(PathBuf, String)>> {
    db.files()
        .system_files()
        .into_iter()
        .map(|file| found_by(db, file))
        .collect()
}

/// what `db` found at the path `file` was looked up by, spelled so that [`all_hold`] reads it back:
/// the digest of a file's text, what [`identity`] says of one that is no text, the names in a
/// directory, those of them starting with the prefixes they were read by where only those were
/// read, or nothing. `None` for a notebook, whose text is not the file's
fn found_by(db: &dyn ruff_db::Db, file: File) -> Option<(PathBuf, String)> {
    let path = file.path(db).as_system_path()?;
    let found = if let Ok(listing) = ruff_db::files::unrecorded_directory_listing(db, path) {
        let entries = listing
            .iter()
            .map(|(name, file_type)| (name.to_owned(), file_type));
        match db.files().listing_prefixes(file) {
            Some(prefixes) => {
                let prefixes: Vec<&str> = prefixes.iter().map(AsRef::as_ref).collect();
                entries_digest(entries, &prefixes)
            }
            None => listing_digest(entries),
        }
    } else if file.exists(db) {
        let text = source_text(db, file);
        if text.is_notebook() {
            return None;
        }
        if text.read_error().is_some() {
            identity(db.system(), path, file.revision(db), file.permissions(db))?
        } else {
            format!("file {}", content_digest(text.as_str().as_bytes()))
        }
    } else {
        "nothing".to_owned()
    };
    Some((path.as_std_path().to_path_buf(), found))
}

/// what is at `path` as `system` reads it now, spelled as [`found_by`] spells it where every entry
/// of a directory is read, or `None` when it cannot be read
pub(crate) fn found_in(system: &dyn System, path: &Path) -> Option<String> {
    found_in_reading(system, path, None)
}

/// what is at `path` as `system` reads it now, spelled as `found` is: a directory's entries whose
/// names start with the prefixes `found` names where it names any, as [`found_by`] spells a
/// directory only those of were read
fn found_in_as(system: &dyn System, path: &Path, found: &str) -> Option<String> {
    found_in_reading(system, path, entries_prefixes(found).as_deref())
}

/// what is at `path` as `system` reads it now, with only a directory's entries whose names start
/// with one of `prefixes` read where it is `Some`
fn found_in_reading(system: &dyn System, path: &Path, prefixes: Option<&[&str]>) -> Option<String> {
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
            Some(match prefixes {
                Some(prefixes) => entries_digest(entries.into_iter(), prefixes),
                None => listing_digest(entries.into_iter()),
            })
        }
        Ok(metadata) => match system.read_to_string(path) {
            Ok(text) => Some(format!("file {}", content_digest(text.as_bytes()))),
            Err(_) => identity(system, path, metadata.revision(), metadata.permissions()),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some("nothing".to_owned()),
        Err(_) => None,
    }
}

/// a file that is no text, as [`found_by`] and [`found_in`] spell it: nothing a database computes is
/// made of what it holds, but the answers of a python it runs are its own
fn identity(
    system: &dyn System,
    path: &SystemPath,
    revision: FileRevision,
    permissions: Option<u32>,
) -> Option<String> {
    let leads_to = system.canonicalize_path(path).ok()?;
    let digest = content_digest(leads_to.as_str().as_bytes());
    let mode = permissions.unwrap_or_default();
    Some(format!("binary {digest} {} {mode}", revision.as_u128()))
}

/// whether every one of `lookups` holds what it held, as `system` reads it now
pub fn all_hold(lookups: &[(PathBuf, String)], system: &dyn System) -> bool {
    lookups
        .par_iter()
        .all(|(path, found)| found_in_as(system, path, found).as_deref() == Some(found.as_str()))
}

/// a directory's entries, as [`found_by`] and [`found_in`] spell them
fn listing_digest(entries: impl Iterator<Item = (String, FileType)>) -> String {
    format!("directory {}", entries_hash(entries))
}

/// the entries of a directory whose names start with one of `prefixes`, as [`found_by`] spells
/// them where only those were read. the prefixes, which no name of an entry holds a `/` of, are
/// spelled too, so that what is there later is read for them as well (see [`entries_prefixes`])
fn entries_digest(entries: impl Iterator<Item = (String, FileType)>, prefixes: &[&str]) -> String {
    let read = entries.filter(|(name, _)| prefixes.iter().any(|prefix| name.starts_with(prefix)));
    format!(
        "entries {} starting {}",
        entries_hash(read),
        prefixes.join("/")
    )
}

/// the prefixes an [`entries_digest`] spelling names, `None` for any other spelling
fn entries_prefixes(found: &str) -> Option<Vec<&str>> {
    let (_, prefixes) = found.strip_prefix("entries ")?.split_once(" starting ")?;
    Some(prefixes.split('/').collect())
}

/// the hash of a directory's entries, in name order
fn entries_hash(entries: impl Iterator<Item = (String, FileType)>) -> String {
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
    format!("{:x}", digest.finalize())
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

    /// a file that is no text holds until another is there, which a link can lead to as well
    #[cfg(unix)]
    #[test]
    fn a_file_that_is_no_text_holds_until_it_is_replaced() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let root = SystemPathBuf::from_path_buf(dir.path().canonicalize().unwrap()).unwrap();
        let python = root.join("python3").into_std_path_buf();
        let written = std::time::SystemTime::UNIX_EPOCH;
        for name in ["first", "second"] {
            let binary = root.join(name).into_std_path_buf();
            std::fs::write(&binary, b"\xcf\xfa\xed\xfe").unwrap();
            std::fs::File::options()
                .write(true)
                .open(&binary)
                .and_then(|file| file.set_modified(written))
                .unwrap();
        }
        std::os::unix::fs::symlink("first", &python).unwrap();
        let db = database(&root);
        let _ = ruff_db::files::system_path_to_file(&db, root.join("python3")).unwrap();

        let lookups = looked_up(&db).unwrap();
        assert!(all_hold(&lookups, db.system()));
        std::fs::remove_file(&python).unwrap();
        std::os::unix::fs::symlink("second", &python).unwrap();
        assert!(!all_hold(&lookups, db.system()));
        std::fs::remove_file(&python).unwrap();
        std::os::unix::fs::symlink("first", &python).unwrap();
        assert!(all_hold(&lookups, db.system()));

        // in its place: another when it is written later, or can be run
        let first = std::fs::File::open(&python).unwrap();
        let permissions = first.metadata().unwrap().permissions();
        first
            .set_permissions(std::fs::Permissions::from_mode(0o755))
            .unwrap();
        assert!(!all_hold(&lookups, db.system()));
        first.set_permissions(permissions.clone()).unwrap();
        assert!(all_hold(&lookups, db.system()));
        first.set_modified(std::time::SystemTime::now()).unwrap();
        assert!(!all_hold(&lookups, db.system()));

        // one that can be run and not read is no text either
        first
            .set_permissions(std::fs::Permissions::from_mode(0o111))
            .unwrap();
        let db = database(&root);
        let _ = ruff_db::files::system_path_to_file(&db, root.join("python3")).unwrap();
        let lookups = looked_up(&db).unwrap();
        assert!(all_hold(&lookups, db.system()));
        first.set_permissions(permissions).unwrap();
        assert!(!all_hold(&lookups, db.system()));
    }

    /// a directory only the entries starting with a prefix of were read is spelled by those alone:
    /// another entry made in it leaves the lookup holding, and one with the prefix does not
    #[test]
    fn a_directory_read_by_prefix_holds_while_its_entries_with_the_prefix_do() {
        let dir = tempfile::tempdir().unwrap();
        let root = SystemPathBuf::from_path_buf(dir.path().canonicalize().unwrap()).unwrap();
        let searched = root.join("above");
        std::fs::create_dir_all(searched.join("tests").as_std_path()).unwrap();
        let db = database(&root);
        let entries: Vec<String> =
            ruff_db::files::directory_entries_starting_with(&db, &searched, "test")
                .unwrap()
                .map(|(name, _)| name.to_owned())
                .collect();
        assert_eq!(entries, ["tests"]);

        let lookups = looked_up(&db).unwrap();
        let (_, found) = lookups
            .iter()
            .find(|(path, _)| path == searched.as_std_path())
            .unwrap();
        assert!(found.starts_with("entries "), "{found}");

        std::fs::write(searched.join("notes.txt").as_std_path(), "").unwrap();
        assert!(all_hold(&lookups, db.system()));
        std::fs::create_dir(searched.join("testing").as_std_path()).unwrap();
        assert!(!all_hold(&lookups, db.system()));
    }

    /// a directory whose every entry was read is spelled by all of them, whichever was read first
    #[test]
    fn a_directory_read_whole_and_by_prefix_is_spelled_by_every_entry() {
        let dir = tempfile::tempdir().unwrap();
        let root = SystemPathBuf::from_path_buf(dir.path().canonicalize().unwrap()).unwrap();
        let prefix_first = root.join("prefix_first");
        let whole_first = root.join("whole_first");
        let reached = root.join("reached");
        for searched in [&prefix_first, &whole_first, &reached] {
            std::fs::create_dir_all(searched.as_std_path()).unwrap();
        }
        let db = database(&root);
        let by_prefix = |searched: &SystemPath| {
            let _ = ruff_db::files::directory_entries_starting_with(&db, searched, "test")
                .unwrap()
                .count();
        };
        by_prefix(&prefix_first);
        let _ = ruff_db::files::directory_listing(&db, &prefix_first).unwrap();
        let _ = ruff_db::files::directory_listing(&db, &whole_first).unwrap();
        by_prefix(&whole_first);
        // a directory reached, as what depends on its revision reaches one, may depend on any
        // of its entries
        let _ = ruff_db::files::system_path_to_directory(&db, &reached).unwrap();
        by_prefix(&reached);

        let lookups = looked_up(&db).unwrap();
        for searched in [&prefix_first, &whole_first, &reached] {
            std::fs::write(searched.join("notes.txt").as_std_path(), "").unwrap();
            assert!(!all_hold(&lookups, db.system()), "{searched}");
            std::fs::remove_file(searched.join("notes.txt").as_std_path()).unwrap();
            assert!(all_hold(&lookups, db.system()), "{searched}");
        }
    }

    /// a directory read by several prefixes is spelled by the entries starting with any of them,
    /// each prefix once however often it was read
    #[test]
    fn a_directory_read_by_several_prefixes_holds_while_the_entries_with_any_of_them_do() {
        let dir = tempfile::tempdir().unwrap();
        let root = SystemPathBuf::from_path_buf(dir.path().canonicalize().unwrap()).unwrap();
        let searched = root.join("above");
        std::fs::create_dir_all(searched.as_std_path()).unwrap();
        let db = database(&root);
        for prefix in ["test", "conf", "test"] {
            let _ = ruff_db::files::directory_entries_starting_with(&db, &searched, prefix)
                .unwrap()
                .count();
        }

        let lookups = looked_up(&db).unwrap();
        let (_, found) = lookups
            .iter()
            .find(|(path, _)| path == searched.as_std_path())
            .unwrap();
        assert!(found.ends_with(" starting conf/test"), "{found}");
        std::fs::write(searched.join("notes.txt").as_std_path(), "").unwrap();
        assert!(all_hold(&lookups, db.system()));
        std::fs::write(searched.join("conftest.py").as_std_path(), "").unwrap();
        assert!(!all_hold(&lookups, db.system()));
        std::fs::remove_file(searched.join("conftest.py").as_std_path()).unwrap();
        std::fs::create_dir(searched.join("tests").as_std_path()).unwrap();
        assert!(!all_hold(&lookups, db.system()));
    }
}
