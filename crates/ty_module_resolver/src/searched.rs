//! which files of a directory that is searched for modules are read to resolve an import from it
//!
//! a project's source is on `sys.path` with all that lies beside it: its data, its repository, the
//! secrets of whoever works on it. what copies such a directory for a checker on another machine
//! copies what this names, and leaves the rest where it is

use ruff_python_stdlib::identifiers::is_identifier;

use crate::by_typed::BY_TYPED;
use crate::editable_hook::BUILD_RECORD;
use crate::resolve::BUILD_MANIFEST;
use crate::shadowing::is_module_file;

/// a directory at or below one that is searched for modules, other than a directory of installed
/// packages, by what is read of it
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SearchedDirectory {
    /// one a search starts in: a line of a `.pth`, an entry of `PYTHONPATH`, the build of an
    /// editable install or a directory its record names
    Root,
    /// one that modules are imported from as those of a package, regular or namespace
    Package,
    /// the metadata of a distribution, beside its modules
    Metadata,
}

impl SearchedDirectory {
    /// what the directory called `name` in this one is, `None` for one nothing is read of
    pub fn directory(self, name: &str) -> Option<Self> {
        match self {
            // an editable install leaves its entry points beside the source it adds
            Self::Root if name.ends_with(".dist-info") || name.ends_with(".egg-info") => {
                Some(Self::Metadata)
            }
            // the stubs of a package are found by the name of their top-level directory
            Self::Root if name.strip_suffix("-stubs").is_some_and(is_identifier) => {
                Some(Self::Package)
            }
            Self::Root | Self::Package => is_identifier(name).then_some(Self::Package),
            Self::Metadata => None,
        }
    }

    /// whether the file called `name` in this directory is read
    pub fn reads(self, name: &str) -> bool {
        match self {
            Self::Root if name == BUILD_RECORD => true,
            Self::Root | Self::Package => {
                is_module_file(name)
                    || matches!(name, "py.typed" | BY_TYPED)
                    // a directory holding one is a build's output, which decides whether it is a
                    // package without an initializer
                    || name == BUILD_MANIFEST
            }
            Self::Metadata => name == "entry_points.txt",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SearchedDirectory::{self, Metadata, Package, Root};

    #[test]
    fn a_module_and_what_says_how_to_read_one_are_read() {
        for directory in [Root, Package] {
            for name in [
                "a.py",
                "a.pyi",
                "a.by",
                "a.byi",
                "__init__.py",
                "a.cpython-313-darwin.so",
                "a.pyd",
                "py.typed",
                "by.typed",
                ".by-manifest",
            ] {
                assert!(directory.reads(name), "{name}");
            }
            for name in [
                ".env",
                ".netrc",
                ".hidden.py",
                "id_key.pem",
                "secrets.json",
                "data.csv",
                "setup.cfg",
                "a-script.py",
                "METADATA",
                "entry_points.txt",
            ] {
                assert!(!directory.reads(name), "{name}");
            }
        }
        assert!(Root.reads("_by_build.json"));
        assert!(!Package.reads("_by_build.json"));
        assert!(Metadata.reads("entry_points.txt"));
        assert!(!Metadata.reads("direct_url.json"));
        assert!(!Metadata.reads("a.py"));
    }

    #[test]
    fn a_directory_an_import_names_is_looked_into() {
        let cases: [(SearchedDirectory, &str, Option<SearchedDirectory>); 11] = [
            (Root, "pkg", Some(Package)),
            (Package, "pkg", Some(Package)),
            (Root, "pkg-stubs", Some(Package)),
            (Package, "pkg-stubs", None),
            (Root, "my-pkg-stubs", None),
            (Root, "a-1.0.dist-info", Some(Metadata)),
            (Root, "a.egg-info", Some(Metadata)),
            (Package, "a.egg-info", None),
            (Root, ".git", None),
            (Root, "1234", None),
            (Metadata, "licenses", None),
        ];
        for (directory, name, expected) in cases {
            assert_eq!(directory.directory(name), expected, "{directory:?} {name}");
        }
    }
}
