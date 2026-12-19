use compact_str::CompactString;

use super::private::FileStatus;
use super::{File, FilePath};
use crate::Db;
use crate::system::{FileType, SystemPath};

/// A cached snapshot of the direct children in a directory.
///
/// The entries are sorted by name for efficient lookups.
#[derive(Clone, Debug, Eq, PartialEq, get_size2::GetSize)]
pub struct DirectoryListing(Box<[(CompactString, FileType)]>);

impl DirectoryListing {
    /// Returns the type of the entry named `name`, if present.
    pub fn file_type(&self, name: &str) -> Option<FileType> {
        self.0
            .binary_search_by(|(candidate, _)| candidate.as_str().cmp(name))
            .ok()
            .map(|index| self.0[index].1)
    }

    /// Returns whether any entry name starts with `prefix`.
    pub fn contains_name_with_prefix(&self, prefix: &str) -> bool {
        let index = self
            .0
            .partition_point(|(candidate, _)| candidate.as_str() < prefix);
        self.0
            .get(index)
            .is_some_and(|(name, _)| name.starts_with(prefix))
    }

    /// Returns whether `name` resolves to a file, following symbolic links.
    pub fn entry_is_file(&self, db: &dyn Db, directory: &SystemPath, name: &str) -> bool {
        match self.file_type(name) {
            Some(FileType::File) => true,
            Some(FileType::Directory) | None => false,
            Some(FileType::Symlink) => super::system_path_to_file(db, directory.join(name)).is_ok(),
        }
    }

    /// Returns whether `name` resolves to a directory, following symbolic links.
    pub fn entry_is_directory(&self, db: &dyn Db, directory: &SystemPath, name: &str) -> bool {
        match self.file_type(name) {
            Some(FileType::Directory) => true,
            Some(FileType::File) | None => false,
            Some(FileType::Symlink) => system_path_to_directory(db, directory.join(name)).is_ok(),
        }
    }

    /// Iterates over the entries in the directory in name order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, FileType)> {
        self.0
            .iter()
            .map(|(name, file_type)| (name.as_str(), *file_type))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, get_size2::GetSize, thiserror::Error)]
#[error("{message}")]
pub struct DirectoryListingError {
    #[get_size(ignore)]
    kind: std::io::ErrorKind,
    message: Box<str>,
}

impl From<std::io::Error> for DirectoryListingError {
    fn from(error: std::io::Error) -> Self {
        Self {
            kind: error.kind(),
            message: error.to_string().into_boxed_str(),
        }
    }
}

/// Interns a directory system path and returns a salsa `File` ingredient.
///
/// Returns `Err` if the path doesn't exist, isn't accessible, or if the path doesn't point to a directory.
///
/// what reaches a directory this way may depend on its revision, which every entry made in it or
/// taken from it changes, so its entries are recorded as all read (see
/// [`Files::listing_prefixes`])
///
/// [`Files::listing_prefixes`]: super::Files::listing_prefixes
#[inline]
pub fn system_path_to_directory(
    db: &dyn Db,
    path: impl AsRef<SystemPath>,
) -> Result<File, DirectoryListingError> {
    let directory = unrecorded_directory(db, path.as_ref())?;
    db.files().record_whole_listing(directory);
    Ok(directory)
}

/// the directory at `path`, interned as [`system_path_to_directory`] interns it, without recording
/// how its entries are read
fn unrecorded_directory(db: &dyn Db, path: &SystemPath) -> Result<File, DirectoryListingError> {
    let file = db.files().system(db, path);

    match file.status(db) {
        FileStatus::IsADirectory => Ok(file),
        FileStatus::Exists => Err(std::io::Error::from(std::io::ErrorKind::NotADirectory).into()),
        FileStatus::NotFound => Err(std::io::Error::from(std::io::ErrorKind::NotFound).into()),
    }
}

/// the entries of the directory at `path`, recorded as all read, as reaching it records them (see
/// [`system_path_to_directory`])
#[inline]
pub fn directory_listing<'db>(
    db: &'db dyn Db,
    path: &SystemPath,
) -> Result<&'db DirectoryListing, DirectoryListingError> {
    let directory = system_path_to_directory(db, path)?;
    directory_listing_query(db, directory).map_err(Clone::clone)
}

/// the entries of the directory at `path` whose names start with `prefix`, in name order,
/// recorded as the only ones read where no other read asks for more (see
/// [`Files::listing_prefixes`]), so that what is computed from them depends on them alone
///
/// [`Files::listing_prefixes`]: super::Files::listing_prefixes
pub fn directory_entries_starting_with<'db>(
    db: &'db dyn Db,
    path: &SystemPath,
    prefix: &str,
) -> Result<impl Iterator<Item = (&'db str, FileType)>, DirectoryListingError> {
    debug_assert!(
        !prefix.is_empty() && !prefix.contains('/'),
        "a prefix of an entry's name is neither empty nor holds a `/`: {prefix:?}"
    );
    let directory = unrecorded_directory(db, path)?;
    db.files().record_listing_prefix(directory, prefix);
    let listing = directory_listing_query(db, directory).map_err(Clone::clone)?;
    let start = listing
        .0
        .partition_point(|(name, _)| name.as_str() < prefix);
    Ok(listing.0[start..]
        .iter()
        .take_while(move |(name, _)| name.starts_with(prefix))
        .map(|(name, file_type)| (name.as_str(), *file_type)))
}

/// the entries of the directory at `path`, without recording them as read: for what reports how
/// directories were read, which reading one this way does not change. what depends on the entries
/// reads them with [`directory_listing`] instead
pub fn unrecorded_directory_listing<'db>(
    db: &'db dyn Db,
    path: &SystemPath,
) -> Result<&'db DirectoryListing, DirectoryListingError> {
    let directory = unrecorded_directory(db, path)?;
    directory_listing_query(db, directory).map_err(Clone::clone)
}

#[salsa::tracked(returns(as_ref), heap_size=ruff_memory_usage::heap_size)]
fn directory_listing_query(
    db: &dyn Db,
    directory: File,
) -> Result<DirectoryListing, DirectoryListingError> {
    let _ = directory.revision(db);
    let _ = directory.permissions(db);

    let path = match directory.path(db) {
        FilePath::System(path) => path,
        FilePath::Vendored(_) | FilePath::SystemVirtual(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "directory listings are only supported for system paths",
            )
            .into());
        }
    };

    let mut entries = db
        .system()
        .read_directory(path)?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let file_type = entry.file_type();
            let path = entry.into_path();
            let name = path.file_name()?;
            Some((CompactString::from(name), file_type))
        })
        .collect::<Vec<_>>();

    entries.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    Ok(DirectoryListing(entries.into_boxed_slice()))
}

#[cfg(test)]
mod tests {
    use crate::files::{File, Files, directory_entries_starting_with, directory_listing};
    use crate::system::{DbWithWritableSystem as _, SystemPath};
    use crate::tests::TestDb;

    fn names(db: &TestDb, directory: &str) -> Vec<String> {
        directory_listing(db, SystemPath::new(directory))
            .unwrap()
            .iter()
            .map(|(name, _)| name.to_string())
            .collect()
    }

    /// the entries starting with a prefix are those the sorted listing holds from the first name
    /// the prefix starts, up to the first it does not
    #[test]
    fn the_entries_starting_with_a_prefix_are_those_whose_names_it_starts() -> std::io::Result<()> {
        let mut db = TestDb::new();
        for name in ["tesa", "test", "test_a.py", "tests", "testz", "tf", "Test"] {
            db.write_file(format!("dir/{name}"), "")?;
        }
        let entries: Vec<&str> =
            directory_entries_starting_with(&db, SystemPath::new("dir"), "test")
                .unwrap()
                .map(|(name, _)| name)
                .collect();
        assert_eq!(entries, ["test", "test_a.py", "tests", "testz"]);
        Ok(())
    }

    /// a change is often reported for a file alone, as a client watching `**/*.py` reports it,
    /// and not for the directory that was made for it: the directory above the new one is still
    /// the one whose entries changed
    #[test]
    fn a_file_written_into_a_new_directory_changes_the_listing_above_it() -> std::io::Result<()> {
        let mut db = TestDb::new();
        db.write_file("src/a.py", "")?;
        assert_eq!(names(&db, "src"), ["a.py"]);

        let file = SystemPath::new("src/pkg/module.py");
        db.writable_system()?
            .create_directory_all(SystemPath::new("src/pkg"))?;
        db.writable_system()?.write_file(file, "")?;
        File::sync_path(&mut db, file);

        assert_eq!(names(&db, "src"), ["a.py", "pkg"]);

        Ok(())
    }

    /// the same holds of a directory reported alone, without the new directory it was made in
    #[test]
    fn a_directory_made_in_a_new_directory_changes_the_listing_above_it() -> std::io::Result<()> {
        let mut db = TestDb::new();
        db.write_file("src/a.py", "")?;
        assert_eq!(names(&db, "src"), ["a.py"]);

        let directory = SystemPath::new("src/pkg/sub");
        db.writable_system()?.create_directory_all(directory)?;
        Files::sync_all_recursive(&mut db, [directory]);

        assert_eq!(names(&db, "src"), ["a.py", "pkg"]);

        Ok(())
    }

    #[test]
    #[cfg(all(unix, feature = "os"))]
    fn symlink_target_changes_without_parent_listing_change() -> std::io::Result<()> {
        use super::system_path_to_directory;
        use crate::Db;
        use crate::files::{File, FilePath};
        use crate::system::{DbWithTestSystem as _, OsSystem};

        #[salsa::tracked]
        fn linked_directory_exists(db: &dyn Db, directory: File) -> bool {
            let FilePath::System(path) = directory.path(db) else {
                return false;
            };
            directory_listing(db, path)
                .is_ok_and(|listing| listing.entry_is_directory(db, path, "link"))
        }

        let temp_dir = tempfile::tempdir()?;
        let root = SystemPath::from_std_path(temp_dir.path())
            .ok_or_else(|| std::io::Error::other("temporary directory is not UTF-8"))?;
        let directory = root.join("src");
        let target = root.join("target");
        let link = directory.join("link");

        let mut db = TestDb::new();
        db.use_system(OsSystem::new(root));
        std::fs::create_dir(directory.as_std_path())?;
        std::os::unix::fs::symlink(target.as_std_path(), link.as_std_path())?;

        let directory_file =
            system_path_to_directory(&db, &directory).map_err(std::io::Error::other)?;

        assert!(!linked_directory_exists(&db, directory_file));

        std::fs::create_dir(target.as_std_path())?;
        // The link's target changed, but the directory containing the link did not.
        File::sync_path(&mut db, &link);

        assert!(linked_directory_exists(&db, directory_file));

        Ok(())
    }

    #[test]
    fn listing_is_sorted() -> std::io::Result<()> {
        let mut db = TestDb::new();
        db.write_file("src/z.py", "")?;
        db.write_file("src/a.py", "")?;

        let path = SystemPath::new("src");
        let listing = directory_listing(&db, path).unwrap();
        assert_eq!(
            listing.iter().map(|(name, _)| name).collect::<Vec<_>>(),
            ["a.py", "z.py"]
        );
        assert!(listing.contains_name_with_prefix("a"));
        assert!(!listing.contains_name_with_prefix("b"));

        Ok(())
    }

    #[test]
    fn empty_and_unavailable_listing() {
        let db = TestDb::new();

        assert_eq!(
            directory_listing(&db, SystemPath::new("/"))
                .unwrap()
                .iter()
                .next(),
            None
        );

        assert_eq!(
            directory_listing(&db, SystemPath::new("missing"))
                .unwrap_err()
                .kind,
            std::io::ErrorKind::NotFound
        );
    }
}
