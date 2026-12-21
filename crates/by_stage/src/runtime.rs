//! where a build puts the runtime helpers, and which copy each module imports
//!
//! # one copy per package, not one at the root
//!
//! a distribution ships packages — directories with an `__init__`, or below a
//! package root holding a basedpython module, which the build writes one — so
//! each package carries a copy of its own. a copy at the tree root would be a
//! top-level module: a distribution that ships root modules would ship it as one,
//! and a second basedpython wheel, built by another version whose helpers differ,
//! overwrites it on install
//!
//! # a module in no package
//!
//! so a module at a module root gets the definitions pasted in. so does a module
//! in a directory that is not a package — a `scripts/` folder beside `src/`, a
//! declared namespace package — which has no import that works both when it is
//! run as a script and when it is imported
//!
//! # a tree nothing ships
//!
//! a tree `by run` stages is run and thrown away, and nothing installs it, so neither
//! reason holds there. every module imports the one copy at the tree's root instead,
//! which the runner finds by its name whatever `sys.path` holds. the helpers then run
//! from a file of their own, at its lines, rather than as lines of the module the
//! transpiler wrote with no line of the `.by` behind them, which a traceback and a
//! debugger can only call line 0
//!
//! a package's copy would not do there: a file `by run` is given the path of runs as a
//! script, with its own directory at the head of `sys.path`, so the modules beside it
//! are imported under names its package is no part of, and it is in no package itself
//!
//! # the import is absolute
//!
//! `from pkg._by_runtime import …` rather than `from ._by_runtime import …`: a
//! relative import fails in a module run as `__main__`, and a project's entry
//! point is exactly that

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use ty_project::ProjectDatabase;

use crate::packages::is_package;
use crate::staging::{Placement, TreeLayout, WheelContents};

/// the copies a build writes
///
/// recorded for every module rather than only those that turned out to call a
/// helper: `by restage` recomputes modules against a tree an earlier build
/// wrote, and an edit that newly reaches for a helper has to find the copy there
#[derive(Debug, Default)]
pub struct RuntimeLayout {
    /// the directory of the tree of each package holding a copy, the tree's root as the empty path
    packages: BTreeSet<PathBuf>,
    /// whether every module imports the copy at the tree's root, as in a tree nothing ships,
    /// rather than its package's, or having the definitions pasted in
    root_copy: bool,
    /// the project root of a tree laid out as a mirror of it, where a package's directory is its
    /// path below the project root rather than its name
    mirror_of: Option<PathBuf>,
    /// what of the project a tree laid out as a wheel's has a place for, which holds no copy for
    /// a package it has none for
    wheel: Option<Arc<WheelContents>>,
}

impl RuntimeLayout {
    /// the layout of a tree a distribution may be made of: a copy in each package, and the
    /// definitions pasted into a module in none
    pub fn shipped() -> Self {
        Self::default()
    }

    /// [`Self::shipped`], of a tree of the project rooted at `root` placed as `placement` says
    pub fn of_tree(placement: &Placement, root: &Path) -> Self {
        match placement {
            Placement::Mirror => Self {
                mirror_of: Some(root.to_path_buf()),
                ..Self::default()
            },
            Placement::Wheel(wheel) => Self {
                wheel: Some(Arc::clone(wheel)),
                ..Self::default()
            },
        }
    }

    /// the layout of what nothing ships, a program `by run` runs: one copy, beside the runner
    pub fn unshipped() -> Self {
        Self {
            root_copy: true,
            ..Self::default()
        }
    }

    /// how the tree this is the runtime layout of lays the project out: a program `by run` runs is
    /// run from the project's own directories, as a mirror of the project lays them out
    pub(crate) fn tree_layout(&self) -> TreeLayout {
        if self.mirror_of.is_some() || self.root_copy {
            TreeLayout::Mirror
        } else {
            TreeLayout::Wheel
        }
    }

    /// whether this is the layout of a tree nothing ships
    pub(crate) fn is_unshipped(&self) -> bool {
        self.root_copy
    }

    /// the copy the module `source`, landing at `relative` in the module tree, imports the
    /// runtime from — or `None` for one that gets the definitions pasted in
    pub(crate) fn package_of(
        &self,
        relative: &Path,
        source: &Path,
        db: &ProjectDatabase,
    ) -> Option<RuntimePackage> {
        if self.root_copy {
            return Some(RuntimePackage {
                name: String::new(),
                directory: PathBuf::new(),
            });
        }
        if let Some(wheel) = &self.wheel
            && !wheel.lays_out(relative, source)
        {
            return None;
        }
        RuntimePackage::of(relative, source, db, self.mirror_of.as_deref())
    }

    /// record that a module importing `package`'s copy was transpiled, whether or
    /// not the transpile succeeded
    pub(crate) fn record(&mut self, package: &RuntimePackage) {
        self.packages.insert(package.directory.clone());
    }

    /// where each copy goes within the tree
    pub fn files(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.packages
            .iter()
            .map(|package| package.join(by_transforms::runtime::FILE_NAME))
    }
}

/// the package whose copy of the runtime a module imports
#[derive(Debug)]
pub(crate) struct RuntimePackage {
    /// the name it is imported by, empty for the tree's root
    name: String,
    /// its directory of the tree
    directory: PathBuf,
}

impl RuntimePackage {
    /// the package `source`, landing at `relative` in the module tree, imports the
    /// runtime from — or `None` for a module in no package, which gets the
    /// definitions pasted in. in a tree laid out as a mirror of the project rooted at `mirror_of`,
    /// its directory is its path below the project root
    fn of(
        relative: &Path,
        source: &Path,
        db: &ProjectDatabase,
        mirror_of: Option<&Path>,
    ) -> Option<Self> {
        let mut components = relative.components();
        let first = components.next()?;
        // a `relative` of one component is the module's own file name: it sits at
        // a module root, in no package
        components.next()?;
        let Component::Normal(package) = first else {
            return None;
        };
        let package = package.to_str()?;
        let project_directory = module_tree_base(relative, source).join(package);
        if !is_package(db, &project_directory) {
            return None;
        }
        let directory = match mirror_of {
            Some(root) => project_directory.strip_prefix(root).ok()?.to_path_buf(),
            None => PathBuf::from(package),
        };
        Some(Self {
            name: package.to_owned(),
            directory,
        })
    }

    /// where the copy is within the tree
    pub(crate) fn file(&self) -> PathBuf {
        self.directory.join(by_transforms::runtime::FILE_NAME)
    }

    /// the module the copy is imported as
    pub(crate) fn module(&self) -> String {
        if self.name.is_empty() {
            by_transforms::runtime::MODULE_NAME.to_owned()
        } else {
            format!("{}.{}", self.name, by_transforms::runtime::MODULE_NAME)
        }
    }
}

/// the directory `relative` is relative to: `source` with as many trailing
/// components dropped as `relative` has. `/p/src/pkg/a.by` laid out at
/// `pkg/a.py` is rooted at `/p/src`
fn module_tree_base(relative: &Path, source: &Path) -> PathBuf {
    source
        .ancestors()
        .nth(relative.components().count())
        .unwrap_or(Path::new(""))
        .to_path_buf()
}

#[cfg(test)]
mod tests {
    use crate::project::{BY_SOURCES, DiscoveredProject, FrozenProjectDatabase, build_project_db};

    use super::*;

    struct Project {
        _directory: tempfile::TempDir,
        root: PathBuf,
        db: FrozenProjectDatabase,
    }

    impl Project {
        fn with(files: &[&str]) -> Self {
            Self::configured(files, "")
        }

        /// a project whose `pyproject.toml` holds `configuration` under `[tool.ty]`
        fn configured(files: &[&str], configuration: &str) -> Self {
            let directory = tempfile::tempdir().expect("tempdir");
            let root = dunce::canonicalize(directory.path()).expect("canonical tempdir");
            std::fs::write(
                root.join("pyproject.toml"),
                format!("[project]\nname = \"p\"\n[tool.ty]\n{configuration}\n"),
            )
            .expect("write");
            for file in files {
                let path = root.join(file);
                std::fs::create_dir_all(path.parent().expect("a file has a parent"))
                    .expect("create");
                std::fs::write(&path, "").expect("write");
            }
            let project = DiscoveredProject::discover(&root).expect("a project");
            let (db, ..) = build_project_db(&project, BY_SOURCES, None).expect("a project db");
            Self {
                _directory: directory,
                root,
                db,
            }
        }

        fn record(&self, layout: &mut RuntimeLayout, relative: &str) -> Option<String> {
            let source = self.root.join("src").join(relative).with_extension("by");
            let package = layout.package_of(Path::new(relative), &source, &self.db)?;
            layout.record(&package);
            Some(package.module())
        }
    }

    /// a copy at the root would be a top-level module of its own
    #[test]
    fn a_root_module_gets_the_definitions_pasted_in() {
        let project = Project::with(&["src/main.by"]);
        let mut layout = RuntimeLayout::default();
        assert_eq!(project.record(&mut layout, "main.py"), None);
        assert_eq!(layout.files().count(), 0);
    }

    #[test]
    fn a_module_in_a_package_imports_that_packages_copy() {
        let project = Project::with(&["src/pkg/__init__.py", "src/pkg/a.by"]);
        let mut layout = RuntimeLayout::default();
        assert_eq!(
            project.record(&mut layout, "pkg/a.py").as_deref(),
            Some("pkg._by_runtime")
        );
        assert_eq!(
            layout.files().collect::<Vec<_>>(),
            vec![PathBuf::from("pkg/_by_runtime.py")]
        );
    }

    /// a package whose `__init__` is itself transpiled is a package all the same
    #[test]
    fn a_by_init_makes_a_package() {
        let project = Project::with(&["src/pkg/__init__.by", "src/pkg/a.by"]);
        let mut layout = RuntimeLayout::default();
        assert_eq!(
            project.record(&mut layout, "pkg/a.py").as_deref(),
            Some("pkg._by_runtime")
        );
    }

    /// a directory holding a basedpython module is a package without an `__init__.by`, and the
    /// build writes it the initializer
    #[test]
    fn a_directory_of_basedpython_modules_makes_a_package() {
        let project = Project::with(&["src/pkg/a.by"]);
        let mut layout = RuntimeLayout::default();
        assert_eq!(
            project.record(&mut layout, "pkg/a.py").as_deref(),
            Some("pkg._by_runtime")
        );
    }

    /// `plugins/tool.py` in a namespace package has no package of its own to hold a copy, so
    /// `plugins._by_runtime` would be a module every distribution adding to it claims
    #[test]
    fn a_module_in_no_package_gets_the_definitions_pasted_in() {
        let project = Project::configured(
            &["src/plugins/tool.by"],
            "environment.namespace-packages = [\"src/plugins\"]",
        );
        let mut layout = RuntimeLayout::default();
        assert_eq!(project.record(&mut layout, "plugins/tool.py"), None);
        assert_eq!(layout.files().count(), 0);
    }

    /// a subpackage ships as part of the package above it
    #[test]
    fn a_subpackage_shares_the_packages_copy() {
        let project = Project::with(&["src/pkg/__init__.py", "src/pkg/sub/deep/a.by"]);
        let mut layout = RuntimeLayout::default();
        assert_eq!(
            project.record(&mut layout, "pkg/sub/deep/a.py").as_deref(),
            Some("pkg._by_runtime")
        );
        assert_eq!(
            layout.files().collect::<Vec<_>>(),
            vec![PathBuf::from("pkg/_by_runtime.py")]
        );
    }

    #[test]
    fn each_package_carries_its_own() {
        let project = Project::with(&["src/one/__init__.py", "src/two/__init__.py"]);
        let mut layout = RuntimeLayout::default();
        project.record(&mut layout, "one/a.py");
        project.record(&mut layout, "two/b.py");
        project.record(&mut layout, "one/c.py");
        assert_eq!(
            layout.files().collect::<Vec<_>>(),
            vec![
                PathBuf::from("one/_by_runtime.py"),
                PathBuf::from("two/_by_runtime.py")
            ]
        );
    }

    /// in a tree nothing ships, a module at a module root imports the copy at the tree's root
    #[test]
    fn an_unshipped_root_module_imports_the_root_copy() {
        let project = Project::with(&["src/main.by"]);
        let mut layout = RuntimeLayout::unshipped();
        assert_eq!(
            project.record(&mut layout, "main.py").as_deref(),
            Some("_by_runtime")
        );
        assert_eq!(
            layout.files().collect::<Vec<_>>(),
            vec![PathBuf::from("_by_runtime.py")]
        );
    }

    /// and so does a module in a directory that is not a package
    #[test]
    fn an_unshipped_module_in_no_package_imports_the_root_copy() {
        let project = Project::configured(
            &["src/plugins/tool.by"],
            "environment.namespace-packages = [\"src/plugins\"]",
        );
        let mut layout = RuntimeLayout::unshipped();
        assert_eq!(
            project.record(&mut layout, "plugins/tool.py").as_deref(),
            Some("_by_runtime")
        );
    }

    /// and so does a module of a package: a file run by its path is in no package, and the
    /// modules it imports are imported under names relative to its own directory
    #[test]
    fn an_unshipped_package_imports_the_root_copy() {
        let project = Project::with(&["src/pkg/__init__.py", "src/pkg/a.by", "src/main.by"]);
        let mut layout = RuntimeLayout::unshipped();
        assert_eq!(
            project.record(&mut layout, "pkg/a.py").as_deref(),
            Some("_by_runtime")
        );
        project.record(&mut layout, "main.py");
        assert_eq!(
            layout.files().collect::<Vec<_>>(),
            vec![PathBuf::from("_by_runtime.py")]
        );
    }

    #[test]
    fn an_unrecorded_layout_writes_nothing() {
        assert_eq!(RuntimeLayout::default().files().count(), 0);
    }
}
