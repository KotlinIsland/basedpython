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
use ruff_db::system::{SystemPath, SystemPathBuf};
use ty_module_resolver::PACKAGE_INITIALIZERS;
use ty_project::{Db as _, ProjectDatabase};

use crate::staging::{Staging, module_relative_path};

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

/// The source roots a distribution's packages come from, of the project `db` holds rooted at
/// `root`, as [`ty_module_resolver::packaging_roots`] says, which the wheel rule of `by check` asks
/// of too.
fn packaging_roots(db: &ProjectDatabase, root: &Path) -> Vec<PathBuf> {
    let Some(system_root) = SystemPath::from_std_path(root) else {
        return vec![root.to_path_buf()];
    };
    let environment = db.project().program(db).resolver_environment(db);
    ty_module_resolver::packaging_roots(
        environment
            .search_paths(db)
            .first_party_roots()
            .map(SystemPath::to_path_buf),
        system_root,
    )
    .into_iter()
    .map(SystemPathBuf::into_std_path_buf)
    .collect()
}

/// a top-level package the build produced
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct StagedPackage {
    /// the name it is imported by
    pub name: String,
    /// its directory, relative to the top of the tree
    pub directory: PathBuf,
}

/// The top-level packages the build produced, as a distribution would ship them.
pub fn staged_packages(
    db: &ProjectDatabase,
    staging: &Staging,
    roots: &[PathBuf],
    root: &Path,
) -> Vec<StagedPackage> {
    let packaging = packaging_roots(db, root);
    // what each path was produced from, which says the root it came out of and the module it is:
    // the file it was written from, or for a directory package's initializer, which is produced
    // from no file, the initializer of the directory it initializes
    let origins = staging
        .entries()
        .filter_map(|(destination, source)| Some((destination, source?.to_path_buf())))
        .chain(
            staging
                .initializers()
                .map(|(destination, directory)| (destination, directory.join("__init__.py"))),
        );
    let mut packages: Vec<StagedPackage> = origins
        .filter(|(_, origin)| {
            packaging
                .iter()
                .any(|candidate| origin.starts_with(candidate))
        })
        .filter_map(|(destination, origin)| {
            let module = module_relative_path(roots, root, &origin);
            let mut components = module.components();
            let package = components.next()?;
            let rest: PathBuf = components.collect();
            matches!(
                rest.to_str(),
                Some("__init__.py" | "__init__.pyi" | "__init__.by" | "__init__.byi")
            )
            .then(|| {
                Some(StagedPackage {
                    name: package.as_os_str().to_str()?.to_owned(),
                    directory: destination.parent()?.to_path_buf(),
                })
            })
            .flatten()
        })
        .collect();
    packages.sort();
    packages.dedup();
    packages
}
