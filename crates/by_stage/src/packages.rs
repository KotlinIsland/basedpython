//! the initializers of the packages basedpython has without one
//!
//! basedpython does not need an `__init__.by`: a directory below a package root that holds a
//! basedpython module is a regular package, and python needs an `__init__.py` to agree. the
//! checker decides which directories those are (see
//! [`ty_module_resolver::is_directory_package_at`]) and the build writes each one it lays a file
//! out in an empty initializer, so the tree python imports has the packages the checker read

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ruff_db::Db as _;
use ruff_db::system::SystemPath;
use ty_module_resolver::PACKAGE_INITIALIZERS;
use ty_project::{Db as _, ProjectDatabase};

use crate::staging::{Staging, laid_out_destination, shipped_directories};

/// whether the project directory `directory` is a package once built: it has an initializer of
/// its own, or it is a directory package the build writes one for
pub(crate) fn is_package(db: &ProjectDatabase, directory: &Path) -> bool {
    let Some(directory) = SystemPath::from_std_path(directory) else {
        return false;
    };
    let system = db.system();
    PACKAGE_INITIALIZERS
        .iter()
        .any(|initializer| system.is_file(&directory.join(initializer)))
        || is_directory_package_at(db, directory)
}

/// whether the project directory `directory` is a package without an initializer of its own, as
/// the checker reads it, which the build writes one for
pub(crate) fn is_directory_package(db: &ProjectDatabase, directory: &Path) -> bool {
    SystemPath::from_std_path(directory)
        .is_some_and(|directory| is_directory_package_at(db, directory))
}

fn is_directory_package_at(db: &ProjectDatabase, directory: &SystemPath) -> bool {
    ty_module_resolver::is_directory_package_at(
        db,
        db.project().program(db).resolver_environment(db),
        directory,
    )
}

/// write the empty initializer of every directory package that `staging` laid a file out in
///
/// every file the staging laid out from a source lands at the source's path below its module
/// root, so each directory between the file and the top of the tree is the build's copy of the
/// matching directory of the project. two module roots holding a directory of the same name lay
/// both out into one, which is given no initializer when either brought one, and an empty one
/// when any is a directory package, which is the same initializer whichever it is credited to.
/// whether python then imports the package `by check` resolves is for [`Staging::finish`] to ask
pub fn stage_package_initializers(
    db: &ProjectDatabase,
    staging: &mut Staging,
) -> anyhow::Result<()> {
    let staged: BTreeSet<&Path> = staging
        .entries()
        .map(|(destination, _)| destination)
        .collect();
    let mut directories: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
    for (destination, source) in staging.laid_out() {
        for (built, project) in destination
            .ancestors()
            .skip(1)
            .zip(source.ancestors().skip(1))
        {
            if built.as_os_str().is_empty() {
                break;
            }
            directories
                .entry(built.to_path_buf())
                .or_default()
                .insert(project.to_path_buf());
        }
    }
    let packages: Vec<(PathBuf, PathBuf)> = directories
        .into_iter()
        .filter(|(built, _)| !staged.contains(built.join("__init__.py").as_path()))
        .filter_map(|(built, projects)| {
            let package = projects.into_iter().find(|project| {
                SystemPath::from_std_path(project)
                    .is_some_and(|project| is_directory_package_at(db, project))
            })?;
            Some((built, package))
        })
        .collect();

    for (built, project) in packages {
        staging.write_initializer(&built.join("__init__.py"), &project)?;
    }
    Ok(())
}

/// the directory packages that `files`, modules of the project, are in, at any depth below the
/// module root holding each: the directories python needs an `__init__.py` in to read them as the
/// packages the checker did
pub fn directory_packages<'a>(
    db: &ProjectDatabase,
    roots: &[PathBuf],
    files: impl IntoIterator<Item = &'a Path>,
) -> BTreeSet<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut packages = BTreeSet::new();
    for file in files {
        let Some(root) = roots.iter().find(|root| file.starts_with(root)) else {
            continue;
        };
        for directory in file.ancestors().skip(1) {
            if directory == root.as_path() || !seen.insert(directory.to_path_buf()) {
                break;
            }
            if SystemPath::from_std_path(directory)
                .is_some_and(|directory| is_directory_package_at(db, directory))
            {
                packages.insert(directory.to_path_buf());
            }
        }
    }
    packages
}

/// what a top-level package the build produced is to python
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PackageKind {
    /// a regular package, with an initializer
    Regular,
    /// a namespace package the project declares at the top of a packaging root, which python
    /// assembles from every directory of its name on the path
    Namespace,
}

/// a top-level package the build produced
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct StagedPackage {
    /// the name it is imported by
    pub name: String,
    /// its directory, relative to the top of the tree
    pub directory: PathBuf,
    /// what it is to python
    pub kind: PackageKind,
}

/// the top-level packages the build produced, as a distribution would ship them: the directories a
/// wheel ships (`shipped_directories`), where the tree laid something of one out
pub fn staged_packages(
    db: &ProjectDatabase,
    staging: &Staging,
    roots: &[PathBuf],
    root: &Path,
) -> Vec<StagedPackage> {
    let mut packages: Vec<StagedPackage> = shipped_directories(db, root)
        .into_iter()
        .flat_map(|(name, directories)| {
            directories
                .into_iter()
                .map(move |shipped| (name.clone(), shipped))
        })
        .filter_map(|(name, shipped)| {
            let project = shipped.path.as_std_path();
            let directory = laid_out_destination(staging.layout(), roots, root, project);
            staging
                .laid_out()
                .chain(staging.initializers())
                .any(|(destination, source)| {
                    destination.starts_with(&directory) && source.starts_with(project)
                })
                .then_some(StagedPackage {
                    name,
                    directory,
                    kind: if shipped.package {
                        PackageKind::Regular
                    } else {
                        PackageKind::Namespace
                    },
                })
        })
        .collect();
    packages.sort();
    packages.dedup();
    packages
}

/// the directories of the tree `staging` lays out a `by.typed` marker goes in, of the packages
/// `packages` the build produced: each regular one, and the outermost regular packages inside each
/// namespace one, as a marker counts only inside a package, and one in a namespace package's own
/// directory would be every distribution's that installs a portion of it
pub fn marked_directories(staging: &Staging, packages: &[StagedPackage]) -> BTreeSet<PathBuf> {
    let initialized: BTreeSet<&Path> = staging
        .entries()
        .filter_map(|(destination, _)| {
            (destination.file_name()? == "__init__.py").then_some(destination.parent()?)
        })
        .collect();
    let mut marked = BTreeSet::new();
    for package in packages {
        match package.kind {
            PackageKind::Regular => {
                marked.insert(package.directory.clone());
            }
            PackageKind::Namespace => {
                marked.extend(
                    initialized
                        .iter()
                        .filter(|directory| {
                            directory.starts_with(&package.directory)
                                && directory
                                    .ancestors()
                                    .skip(1)
                                    .take_while(|above| *above != package.directory)
                                    .all(|above| !initialized.contains(above))
                        })
                        .map(|directory| directory.to_path_buf()),
                );
            }
        }
    }
    marked
}

/// each of the packages `packages` by name, with the directories of the tree holding it, in the
/// form the build record keeps them: relative to the tree, `/` between their names, `.` the top
pub fn installs(packages: &[StagedPackage]) -> BTreeMap<String, Vec<String>> {
    let mut installs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for package in packages {
        let parent = package.directory.parent().unwrap_or(Path::new(""));
        let names: Vec<&str> = parent
            .components()
            .filter_map(|component| component.as_os_str().to_str())
            .collect();
        let holder = if names.is_empty() {
            ".".to_owned()
        } else {
            names.join("/")
        };
        let holders = installs.entry(package.name.clone()).or_default();
        if !holders.contains(&holder) {
            holders.push(holder);
        }
    }
    installs
}
