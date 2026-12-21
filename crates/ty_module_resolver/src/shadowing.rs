//! the module names `by check` and python, importing from the tree `by build` lays the project out
//! in, resolve to different modules
//!
//! `by build`, `by run` and `by compile` lay the project out as a mirror of itself, every file at
//! its path below the project root, and run python with the directory at the head of `sys.path`
//! first, the project root for a module and a script's own directory for a script, followed by
//! the project's extra paths, the program's own `PYTHONPATH` and the module roots, the order
//! `by check` reads them in, then the standard library and the installed packages. `by check`
//! searches the extra search paths (`PYTHONPATH` among them), then the first-party roots, then the
//! standard library and the installed packages, editable installs among them, and never the
//! head. the two can take a name from different places, and a program `by check` passes would
//! then run a module other than the one checked, or fail to import one `by check` resolved
//!
//! so for a name, `by check`'s answer is asked of its own resolver, and python's is worked out
//! from the tree as the build lays it out ([`Tree`]), searched as python's import system searches
//! a directory: of a name, it takes a package before a module, an extension module before a
//! source and a source before bytecode, and makes a directory without an initializer a portion of
//! a namespace package only where no directory on its path holds a module or a package of the
//! name. python imports a builtin module before it searches any directory, and never reads a
//! stub. the tree holds no file the build leaves out: one the project's configuration excludes,
//! one in a directory the build never lays out, a symlink, one outside the project. `by check` and
//! python agree on a name where they take the same module file, or the same directory package, or
//! where `by check` reads a stub of the kind of what python imports, which is what a stub is for
//!
//! every name every module root, extra search path and editable install provides is asked about,
//! and every name inside a package the two agree on. a namespace package `by check` reads where
//! python finds nothing is no disagreement of its own: the names inside it are asked about in
//! turn, python finding none of them, so a namespace package holding no module is never one. a
//! module `by check` resolves where python finds nothing is one, unless the build leaves it out by
//! a rule of its own or of the project's configuration ([`Tree::leaves_out`]), which says it is no
//! module of the program. so where python finds nothing of a name, and the build leaves out by
//! such a rule everything that provides it, `by check` is not asked about it: whatever it resolves
//! the name to is one of those, a namespace package of them, or nothing. asking would read the
//! directories the build never lays out, which a build, a run or a test writes into all the time.
//! inside a directory the build leaves out by such a rule, where python finds nothing, nothing is
//! asked about. a directory that is itself a search path provides no name to the one holding it
//!
//! a name the program imports runs its module as that name, whose relative imports python resolves
//! against it, while `by check` reads a file below roots nested in one another as the name the
//! first of them gives it: such a module is asked about for each of its relative imports too

use std::cell::{OnceCell, RefCell};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::rc::Rc;

use ruff_db::PythonFile;
use ruff_db::files::{File, FilePath, directory_listing, system_path_to_file};
use ruff_db::parsed::parsed_module;
use ruff_db::system::{FileType, SystemPath, SystemPathBuf};
use ruff_python_ast::helpers::{is_not_type_checking_condition, is_type_checking_condition};
use ruff_python_ast::statement_visitor::{StatementVisitor, walk_stmt};
use ruff_python_ast::{PythonVersion, Stmt};
use ruff_python_stdlib::identifiers::is_identifier;
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::distributions::{DistributionName, distribution_index};
use crate::module::{Module, ModuleKind};
use crate::resolve::{
    BUILD_MANIFEST, PACKAGE_INITIALIZERS, UNBUILT_DIRECTORIES, file_to_module,
    resolve_module_after_first_party,
};
use crate::{
    Db, ImportingFile, ModuleName, ModuleResolveMode, ResolverEnvironment, ResolverFile,
    is_directory_package_at, resolve_module_confident, resolve_real_module_confident, search_paths,
};

/// what reads a module file
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Form {
    /// an extension module, which python's finder tries first
    Extension,
    /// a source, `.py`, or `.by` for `by check`
    Source,
    /// bytecode, `.pyc`, which python's finder tries last
    Bytecode,
    /// a stub, `.pyi` or `.byi`, which only `by check` reads
    Stub,
}

/// the name `by check` finds the module file `file` as, and what reads it, `None` for a file that
/// is no module
///
/// a module `name` is `name` followed by a suffix: a source, stub or bytecode suffix, or one of
/// the interpreter's extension suffixes ([`extension_module_name`]). a name that is no identifier
/// is no module an import can name
fn module_file(file: &str) -> Option<(&str, Form)> {
    let (name, form) = [
        (".py", Form::Source),
        (".by", Form::Source),
        (".pyi", Form::Stub),
        (".byi", Form::Stub),
        (".pyc", Form::Bytecode),
    ]
    .into_iter()
    .find_map(|(suffix, form)| Some((file.strip_suffix(suffix)?, form)))
    .or_else(|| Some((extension_module_name(file)?, Form::Extension)))?;
    is_identifier(name).then_some((name, form))
}

/// whether `file`, a file name, is a module file `by check` finds a module as: a `.py`, `.by`, `.pyi`, `.byi`
/// or `.pyc` source, or an extension module, whose name is an identifier
pub fn is_module_file(file: &str) -> bool {
    module_file(file).is_some()
}

/// the name python imports the file `file` as, and what reads it, `None` for a file python never
/// imports: a stub, a basedpython source, or no module at all
fn imported_file(file: &str) -> Option<(&str, Form)> {
    let (name, form) = [(".py", Form::Source), (".pyc", Form::Bytecode)]
        .into_iter()
        .find_map(|(suffix, form)| Some((file.strip_suffix(suffix)?, form)))
        .or_else(|| Some((extension_module_name(file)?, Form::Extension)))?;
    is_identifier(name).then_some((name, form))
}

/// what is left of the extension module file `file` once one of cpython's extension suffixes is
/// taken off it, `None` for a file without one
///
/// an interpreter finds an extension module as its name followed by one of its extension
/// suffixes. cpython's are `.so` (`.pyd` on windows), the stable abi's `.abi3.so`, and one naming
/// the interpreter's own abi, which begins `.cpython-` (`.cpython-313-darwin.so`), or on windows
/// `.cp` and the version (`.cp313-win_amd64.pyd`). no other dotted part comes off, so `a.b.so` is
/// the module `a.b`, which no import can name
fn extension_module_name(file: &str) -> Option<&str> {
    if let Some(stem) = file.strip_suffix(".so") {
        Some(match stem.rsplit_once('.') {
            Some((name, tag)) if tag == "abi3" || tag.starts_with("cpython-") => name,
            _ => stem,
        })
    } else {
        let stem = file.strip_suffix(".pyd")?;
        Some(match stem.rsplit_once('.') {
            Some((name, tag))
                if tag
                    .strip_prefix("cp")
                    .is_some_and(|version| version.starts_with(|c: char| c.is_ascii_digit())) =>
            {
                name
            }
            _ => stem,
        })
    }
}

/// what the build does with a path of the project
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BuildInput {
    /// a directory, which the build walks into
    Directory,
    /// a basedpython source, which the build transpiles
    Source,
    /// any other file, which the build copies
    File,
}

impl BuildInput {
    /// what the build does with the file `path`
    fn of_file(path: &SystemPath) -> Self {
        if path.extension() == Some("by") {
            BuildInput::Source
        } else {
            BuildInput::File
        }
    }
}

/// whether the build, by a rule of its own, lays out nothing of the path `path` of the project
/// `project_root`: a hidden directory or one of [`UNBUILT_DIRECTORIES`] holds it, or is it, or a
/// build's own output does, which its manifest marks, or it is a symlink or below one, which the
/// build never follows. a path outside the project is left out by no rule: the build lays out
/// nothing outside the project at all
///
/// the rules the project's configuration adds are the caller's to add
pub fn left_out_by_the_build(
    db: &dyn Db,
    project_root: &SystemPath,
    path: &SystemPath,
    input: BuildInput,
) -> bool {
    let Ok(below) = path.strip_prefix(project_root) else {
        return false;
    };
    let directories = match input {
        BuildInput::Directory => Some(below),
        BuildInput::Source | BuildInput::File => below.parent(),
    };
    let Some(directories) = directories else {
        return false;
    };
    if directories.components().any(|component| {
        let name = component.as_str();
        name.starts_with('.') || UNBUILT_DIRECTORIES.contains(&name)
    }) || crosses_symlink(db, project_root, path)
    {
        return true;
    }
    let directory = match input {
        BuildInput::Directory => Some(path),
        BuildInput::Source | BuildInput::File => path.parent(),
    };
    // the manifest is asked for on its own, and not through the directory's listing, which a
    // build changes with every file it writes there
    directory.is_some_and(|directory| {
        directory
            .ancestors()
            .take_while(|ancestor| *ancestor != project_root)
            .any(|ancestor| system_path_to_file(db, ancestor.join(BUILD_MANIFEST)).is_ok())
    })
}

/// the project file a file of the tree is laid out from
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// a copy of the file, or what the build made of it
    File(SystemPathBuf),
    /// nothing: the build writes the empty initializer of the directory package, the project
    /// directory, itself
    Initializer(SystemPathBuf),
    /// more than one file, all laid out at one path, which the build refuses
    Collision(Box<[SystemPathBuf]>),
}

impl Origin {
    /// the project directory `depth` directories above the file, which the tree lays out
    /// `depth` directories above the file's own place
    fn directory(&self, depth: usize) -> Vec<SystemPathBuf> {
        let above = |file: &SystemPath| file.ancestors().nth(depth).map(SystemPath::to_path_buf);
        match self {
            Origin::File(file) => above(file).into_iter().collect(),
            // the initializer stands where the directory's own would
            Origin::Initializer(directory) => directory
                .ancestors()
                .nth(depth.saturating_sub(1))
                .map(SystemPath::to_path_buf)
                .into_iter()
                .collect(),
            Origin::Collision(files) => files.iter().filter_map(|file| above(file)).collect(),
        }
    }

    /// the origin of a file laid out from all of `files`, at least one
    fn of(mut files: Vec<SystemPathBuf>) -> Self {
        if files.len() == 1
            && let Some(file) = files.pop()
        {
            Origin::File(file)
        } else {
            Origin::Collision(files.into_boxed_slice())
        }
    }
}

/// an entry of a directory of the tree
#[derive(Clone, Debug)]
pub enum TreeEntry {
    File(Origin),
    /// a directory, with the project directories laid out in it
    Directory(Vec<SystemPathBuf>),
}

/// the tree the build lays the project out in, which python imports the project's modules from
pub trait Tree {
    /// the entries directly in the directory of the tree whose path below the top of the tree is
    /// `directory`, by name
    fn listing(&self, db: &dyn Db, directory: &[String]) -> BTreeMap<String, TreeEntry>;

    /// whether the build leaves the path `path` of the project out of the tree by a rule of its
    /// own ([`left_out_by_the_build`]) or of the project's configuration, which says nothing of
    /// it is a module of the program
    ///
    /// the build leaves out more than that: a symlink, and anything outside the project. a module
    /// `by check` resolves there is one a program it passes can import, and python cannot
    fn leaves_out(&self, db: &dyn Db, path: &SystemPath, input: BuildInput) -> bool;

    /// `path` with its symlinks resolved, as far as they resolve
    fn canonical(&self, db: &dyn Db, path: &SystemPath) -> SystemPathBuf;
}

/// whether the build leaves a path out of the tree by a rule ([`Tree::leaves_out`])
type LeavesOut<'a> = dyn Fn(&SystemPath, BuildInput) -> bool + 'a;

/// a tree the build has laid out, as the files it wrote there
pub struct LaidOutTree<'a> {
    files: BTreeMap<Vec<String>, Origin>,
    leaves_out: Box<LeavesOut<'a>>,
}

impl<'a> LaidOutTree<'a> {
    /// a tree of no file yet, of a build that leaves a path out by its rules where `leaves_out`
    /// says it does ([`Tree::leaves_out`])
    pub fn new(leaves_out: impl Fn(&SystemPath, BuildInput) -> bool + 'a) -> Self {
        Self {
            files: BTreeMap::new(),
            leaves_out: Box::new(leaves_out),
        }
    }

    /// record the file at `path` below the top of the tree, laid out from `origin`
    pub fn add(&mut self, path: Vec<String>, origin: Origin) {
        self.files.insert(path, origin);
    }
}

impl Tree for LaidOutTree<'_> {
    fn listing(&self, _db: &dyn Db, directory: &[String]) -> BTreeMap<String, TreeEntry> {
        let mut listing = BTreeMap::new();
        for (path, origin) in self.files.range(directory.to_vec()..) {
            let Some(below) = path.strip_prefix(directory) else {
                break;
            };
            match below {
                [] => {}
                [name] => {
                    listing.insert(name.clone(), TreeEntry::File(origin.clone()));
                }
                [name, inside @ ..] => {
                    let entry = listing
                        .entry(name.clone())
                        .or_insert_with(|| TreeEntry::Directory(Vec::new()));
                    if let TreeEntry::Directory(directories) = entry {
                        for directory in origin.directory(inside.len()) {
                            if !directories.contains(&directory) {
                                directories.push(directory);
                            }
                        }
                    }
                }
            }
        }
        listing
    }

    fn leaves_out(&self, _db: &dyn Db, path: &SystemPath, input: BuildInput) -> bool {
        (self.leaves_out)(path, input)
    }

    // the build runs once, and changes nothing a later run would have to notice
    fn canonical(&self, db: &dyn Db, path: &SystemPath) -> SystemPathBuf {
        db.system()
            .canonicalize_path(path)
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

/// how the build lays the project out, and so where python looks for its modules
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum PythonSearch<'a> {
    /// every file at its path below the project root, each search path of the checker's inside
    /// the project its own directory, searched in the checker's order after `PYTHONPATH`, and
    /// `head`, where there is one, ahead of them all: the directory python puts at the head of
    /// `sys.path`, the project root for a module run and a script's own directory for a script,
    /// which `started` says the program is
    Mirror {
        head: Option<&'a SystemPath>,
        started: Started,
    },
    /// the packages of the packaging roots `roots` laid out in one directory, as a wheel installs
    /// them among the installed packages, which python searches after `PYTHONPATH` and the
    /// standard library ([`WheelTree`]), which every other distribution installed into the
    /// environment checked installs into too, of which `distribution` is the project's own
    Wheel {
        roots: &'a [SystemPathBuf],
        distribution: Option<&'a DistributionName>,
    },
}

/// how python starts the program of a mirror, which says what it has imported before the program
/// runs, whatever directory of `sys.path` holds a module of the name
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Started {
    /// as `python -m` runs a module, which imports `runpy` first
    Module,
    /// as `python path/to/script.py` runs a script
    Script,
}

impl Started {
    /// whether python, on the version of the minor version given, has imported the top-level
    /// module of the standard library's of the name given before the program runs
    fn imported_before(self) -> fn(u8, &str) -> bool {
        match self {
            Started::Module => ruff_python_stdlib::sys::is_imported_before_a_module,
            Started::Script => ruff_python_stdlib::sys::is_imported_before_a_script,
        }
    }
}

/// what `walk` finds of a program started from the project root either way python starts one: a
/// module run as `python -m` runs one there, and a script there, which python has imported other
/// modules before. a name found either way, as `walk` gives it the first way it finds it
pub fn started_either_way(
    walk: impl Fn(Started) -> Box<[ShadowedModule]>,
) -> Box<[ShadowedModule]> {
    let mut found = walk(Started::Module).into_vec();
    for module in walk(Started::Script) {
        if !found.iter().any(|known| known.name() == module.name()) {
            found.push(module);
        }
    }
    found.into_boxed_slice()
}

/// the roots a wheel of the project rooted at `project_root` ships packages from, of its first-party
/// roots `first_party`: those it declares, and the project root only where it is the only one, which
/// otherwise holds what is no part of the distribution, its `tests` and its scripts
pub fn packaging_roots(
    first_party: impl IntoIterator<Item = SystemPathBuf>,
    project_root: &SystemPath,
) -> Vec<SystemPathBuf> {
    let first_party: Vec<SystemPathBuf> = first_party
        .into_iter()
        .filter(|root| root.starts_with(project_root))
        .collect();
    let declared: Vec<SystemPathBuf> = first_party
        .iter()
        .filter(|root| root.as_path() != project_root)
        .cloned()
        .collect();
    if declared.is_empty() && !first_party.is_empty() {
        vec![project_root.to_path_buf()]
    } else {
        declared
    }
}

/// a project directory a wheel ships as a directory at the top of the directory it installs into
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShippedDirectory {
    pub path: SystemPathBuf,
    /// whether it is a package, rather than a portion of a namespace package the project declares
    pub package: bool,
}

/// the tree a wheel of the project installs, worked out from the project's files as
/// [`PredictedTree`] works out the build's: the directories it ships of the packaging roots laid
/// out in one directory, a package of two roots one package, and nothing else, as a wheel ships no
/// module outside a package. a root's directory is shipped where it is a package of that root, or
/// the project declares it a namespace package: a directory of the name in another root is shipped
/// on its own account
pub struct WheelTree<'a> {
    inner: PredictedTree<'a>,
    roots: &'a [SystemPathBuf],
    /// the project's own distribution, whose files of an earlier install the wheel replaces
    distribution: Option<&'a DistributionName>,
    shipped: OnceCell<BTreeMap<String, Vec<ShippedDirectory>>>,
}

impl<'a> WheelTree<'a> {
    pub fn new(
        db: &dyn Db,
        resolver_environment: ResolverEnvironment<'a>,
        project_root: &'a SystemPath,
        roots: &'a [SystemPathBuf],
        distribution: Option<&'a DistributionName>,
        leaves_out: &'a LeavesOut<'a>,
    ) -> Self {
        Self {
            inner: PredictedTree::new(
                db,
                resolver_environment,
                Some(project_root),
                PythonSearch::Wheel {
                    roots,
                    distribution,
                },
                leaves_out,
            ),
            roots,
            distribution,
            shipped: OnceCell::new(),
        }
    }

    /// how python searches it
    pub fn search(&self) -> PythonSearch<'a> {
        PythonSearch::Wheel {
            roots: self.roots,
            distribution: self.distribution,
        }
    }

    /// the project directories the wheel ships, by the name each is installed as
    pub fn shipped(&self, db: &dyn Db) -> &BTreeMap<String, Vec<ShippedDirectory>> {
        self.shipped.get_or_init(|| {
            self.inner
                .listing(db, &[])
                .into_iter()
                .filter_map(|(name, entry)| {
                    let TreeEntry::Directory(directories) = entry else {
                        return None;
                    };
                    let shipped: Vec<_> = directories
                        .into_iter()
                        .filter_map(|path| self.ships_directory(db, path))
                        .collect();
                    (!shipped.is_empty()).then_some((name, shipped))
                })
                .collect()
        })
    }

    /// `path`, a directory directly in a packaging root, as the wheel ships it, where it does
    fn ships_directory(&self, db: &dyn Db, path: SystemPathBuf) -> Option<ShippedDirectory> {
        let environment = self.inner.resolver_environment;
        let package = PACKAGE_INITIALIZERS.iter().any(|initializer| {
            directory_listing(db, &path)
                .is_ok_and(|entries| entries.file_type(initializer) == Some(FileType::File))
                && self.inner.laid_out_file(&path, initializer).is_some()
        }) || is_directory_package_at(db, environment, &path);
        (package
            || environment
                .search_paths(db)
                .namespace_packages()
                .contains(&path))
        .then_some(ShippedDirectory { path, package })
    }

    /// the directory directly in a packaging root, the deepest holding `path`, that `path` is or is
    /// below, `None` for a root itself and for a path below none
    fn top(&self, path: &SystemPath) -> Option<SystemPathBuf> {
        let root = self
            .roots
            .iter()
            .filter(|root| path.starts_with(root))
            .max_by_key(|root| root.components().count())?;
        let first = path.strip_prefix(root).ok()?.components().next()?;
        Some(root.join(first.as_str()))
    }

    /// whether the wheel ships the project file `path`: one below a directory it ships
    pub fn ships(&self, db: &dyn Db, path: &SystemPath) -> bool {
        self.top(path).is_some_and(|top| {
            *top != *path
                && self
                    .shipped(db)
                    .values()
                    .flatten()
                    .any(|shipped| shipped.path == top)
        }) && !self.inner.leaves_out(db, path, BuildInput::of_file(path))
    }
}

impl Tree for WheelTree<'_> {
    fn listing(&self, db: &dyn Db, directory: &[String]) -> BTreeMap<String, TreeEntry> {
        let Some((name, _)) = directory.split_first() else {
            return self
                .shipped(db)
                .iter()
                .map(|(name, shipped)| {
                    let directories = shipped.iter().map(|shipped| shipped.path.clone()).collect();
                    (name.clone(), TreeEntry::Directory(directories))
                })
                .collect();
        };
        let Some(shipped) = self.shipped(db).get(name) else {
            return BTreeMap::new();
        };
        self.inner.listing_of(db, directory, &|base| {
            let top = base.join(name);
            shipped.iter().any(|shipped| shipped.path == top)
        })
    }

    fn leaves_out(&self, db: &dyn Db, path: &SystemPath, input: BuildInput) -> bool {
        // what is below a packaging root and in no directory of it the wheel ships is no part of it
        self.inner.leaves_out(db, path, input)
            || self.top(path).is_some_and(|top| {
                *top == *path && input != BuildInput::Directory
                    || !self
                        .shipped(db)
                        .values()
                        .flatten()
                        .any(|shipped| shipped.path == top)
            })
    }

    fn canonical(&self, db: &dyn Db, path: &SystemPath) -> SystemPathBuf {
        self.inner.canonical(db, path)
    }
}

/// the tree the build would lay the project out in, worked out from the project's files: each
/// file below a placement root at its path below the deepest one holding it, and each file below
/// none at its path below the project root
///
/// a file is left out as the build leaves it out: one `leaves_out` says it leaves out
/// ([`Tree::leaves_out`]), and a symlink, or one below a symlink. a basedpython source is laid out
/// as the python the build makes of it, a directory where the build lays out a file below it, and
/// a directory package with the initializer the build writes it
pub struct PredictedTree<'a> {
    resolver_environment: ResolverEnvironment<'a>,
    project_root: Option<&'a SystemPath>,
    /// the directories files are laid out relative to
    bases: Vec<SystemPathBuf>,
    leaves_out: &'a LeavesOut<'a>,
    /// whether the build lays out a file below each project directory asked about
    holds: RefCell<FxHashMap<SystemPathBuf, bool>>,
}

impl<'a> PredictedTree<'a> {
    pub fn new(
        db: &dyn Db,
        resolver_environment: ResolverEnvironment<'a>,
        project_root: Option<&'a SystemPath>,
        search: PythonSearch<'_>,
        leaves_out: &'a LeavesOut<'a>,
    ) -> Self {
        let mut bases = match (project_root, search) {
            (_, PythonSearch::Wheel { roots, .. }) => roots.to_vec(),
            (Some(project_root), PythonSearch::Mirror { .. }) => vec![project_root.to_path_buf()],
            (None, PythonSearch::Mirror { .. }) => resolver_environment
                .search_paths(db)
                .first_party_roots()
                .map(SystemPath::to_path_buf)
                .collect(),
        };
        if let Some(project_root) = project_root
            && !matches!(search, PythonSearch::Wheel { .. })
            && !bases.iter().any(|base| base.as_path() == project_root)
        {
            bases.push(project_root.to_path_buf());
        }
        Self {
            resolver_environment,
            project_root,
            bases,
            leaves_out,
            holds: RefCell::default(),
        }
    }

    /// the directory of `base` the build lays out at `directory` below the top of the tree,
    /// `None` where it lays none out there: where `base` is below a symlink, or a directory
    /// between them is a symlink, another base, one the build leaves out or none at all
    fn laid_out_directory(
        &self,
        db: &dyn Db,
        base: &SystemPath,
        directory: &[String],
    ) -> Option<SystemPathBuf> {
        if (self.leaves_out)(base, BuildInput::Directory)
            || self
                .project_root
                .is_some_and(|root| crosses_symlink(db, root, base))
        {
            return None;
        }
        let mut path = base.to_path_buf();
        for name in directory {
            let entries = directory_listing(db, &path).ok()?;
            if entries.file_type(name) != Some(FileType::Directory) {
                return None;
            }
            path.push(name);
            if self.bases.contains(&path) || (self.leaves_out)(&path, BuildInput::Directory) {
                return None;
            }
        }
        Some(path)
    }

    /// the name the build lays the project file `name` in the directory `directory` out as, `None`
    /// where it leaves it out
    fn laid_out_file(&self, directory: &SystemPath, name: &str) -> Option<String> {
        let path = directory.join(name);
        if let Some(stem) = name.strip_suffix(".by") {
            (!(self.leaves_out)(&path, BuildInput::Source)).then(|| format!("{stem}.py"))
        } else {
            (!(self.leaves_out)(&path, BuildInput::File)).then(|| name.to_owned())
        }
    }

    /// whether the build lays out a file below the project directory `directory`, which it walks
    /// into
    fn holds_laid_out_file(&self, db: &dyn Db, directory: &SystemPath) -> bool {
        if let Some(holds) = self.holds.borrow().get(directory) {
            return *holds;
        }
        let holds = directory_listing(db, directory).is_ok_and(|entries| {
            entries.iter().any(|(name, file_type)| match file_type {
                FileType::File => self.laid_out_file(directory, name).is_some(),
                FileType::Directory => {
                    let entry = directory.join(name);
                    !self.bases.contains(&entry)
                        && !(self.leaves_out)(&entry, BuildInput::Directory)
                        && self.holds_laid_out_file(db, &entry)
                }
                FileType::Symlink => false,
            })
        });
        self.holds
            .borrow_mut()
            .insert(directory.to_path_buf(), holds);
        holds
    }

    /// the entries directly in the directory of the tree `directory` ([`Tree::listing`]) that the
    /// files below the bases `of` takes are laid out as
    fn listing_of(
        &self,
        db: &dyn Db,
        directory: &[String],
        of: &dyn Fn(&SystemPath) -> bool,
    ) -> BTreeMap<String, TreeEntry> {
        let mut files: BTreeMap<String, Vec<SystemPathBuf>> = BTreeMap::new();
        let mut directories: BTreeMap<String, Vec<SystemPathBuf>> = BTreeMap::new();
        let mut projects = Vec::new();
        for base in self.bases.iter().filter(|base| of(base)) {
            let Some(path) = self.laid_out_directory(db, base, directory) else {
                continue;
            };
            let Ok(entries) = directory_listing(db, &path) else {
                continue;
            };
            for (name, file_type) in entries.iter() {
                let entry = path.join(name);
                match file_type {
                    FileType::Symlink => {}
                    FileType::File => {
                        if let Some(laid_out) = self.laid_out_file(&path, name) {
                            files.entry(laid_out).or_default().push(entry);
                        }
                    }
                    FileType::Directory => {
                        if !self.bases.contains(&entry)
                            && !(self.leaves_out)(&entry, BuildInput::Directory)
                            && self.holds_laid_out_file(db, &entry)
                        {
                            directories.entry(name.to_owned()).or_default().push(entry);
                        }
                    }
                }
            }
            if self.holds_laid_out_file(db, &path) {
                projects.push(path);
            }
        }
        let mut listing: BTreeMap<String, TreeEntry> = directories
            .into_iter()
            .map(|(name, directories)| (name, TreeEntry::Directory(directories)))
            .collect();
        for (name, files) in files {
            if let Entry::Vacant(entry) = listing.entry(name) {
                entry.insert(TreeEntry::File(Origin::of(files)));
            }
        }
        if !directory.is_empty()
            && !listing.contains_key("__init__.py")
            && let Some(package) = projects
                .into_iter()
                .find(|project| is_directory_package_at(db, self.resolver_environment, project))
        {
            listing.insert(
                "__init__.py".to_owned(),
                TreeEntry::File(Origin::Initializer(package)),
            );
        }
        listing
    }
}

/// whether a directory or file between `project_root` and `path`, `path` included, is a symlink,
/// which the build never follows
fn crosses_symlink(db: &dyn Db, project_root: &SystemPath, path: &SystemPath) -> bool {
    let Ok(below) = path.strip_prefix(project_root) else {
        return false;
    };
    let mut directory = project_root.to_path_buf();
    for component in below.components() {
        let name = component.as_str();
        if directory_listing(db, &directory)
            .is_ok_and(|entries| entries.file_type(name) == Some(FileType::Symlink))
        {
            return true;
        }
        directory.push(name);
    }
    false
}

impl Tree for PredictedTree<'_> {
    fn listing(&self, db: &dyn Db, directory: &[String]) -> BTreeMap<String, TreeEntry> {
        self.listing_of(db, directory, &|_| true)
    }

    fn leaves_out(&self, _db: &dyn Db, path: &SystemPath, input: BuildInput) -> bool {
        (self.leaves_out)(path, input)
    }

    /// a symlink outside the project is taken as it stands: the project's own files are what a
    /// change to the project changes. resolving one inside it reads the file system behind the
    /// database's back, which a later revision then has to ask again
    fn canonical(&self, db: &dyn Db, path: &SystemPath) -> SystemPathBuf {
        if self
            .project_root
            .is_some_and(|root| crosses_symlink(db, root, path))
        {
            db.report_untracked_read();
            db.system()
                .canonicalize_path(path)
                .unwrap_or_else(|_| path.to_path_buf())
        } else {
            path.to_path_buf()
        }
    }
}

/// the directories inside the project `project_root` that the build lays files out relative to,
/// in the order they are searched in: every system search path inside it
///
/// the build places each file below the deepest of them holding it, and each file below none
/// relative to the project root
pub fn placement_roots(
    db: &dyn Db,
    resolver_environment: ResolverEnvironment<'_>,
    project_root: &SystemPath,
) -> Vec<SystemPathBuf> {
    let mut roots: Vec<SystemPathBuf> = Vec::new();
    for path in search_paths(db, resolver_environment, ModuleResolveMode::Typing)
        .filter_map(|search_path| search_path.as_system_path())
        .filter(|path| path.starts_with(project_root))
    {
        if !roots.iter().any(|root| root.as_path() == path) {
            roots.push(path.to_path_buf());
        }
    }
    roots
}

/// a directory python searches for a name
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum PythonDirectory {
    /// a directory of the tree, by its path below the top of the tree
    Tree(Vec<String>),
    /// a directory outside the tree, as of `PYTHONPATH`
    System(SystemPathBuf),
    /// the standard library and the installed packages, which `by check` searches in the same
    /// order after its first-party roots, and which python searches last
    Rest,
    /// the standard library alone, which python searches ahead of a wheel installed among the
    /// installed packages
    Stdlib,
}

impl PythonDirectory {
    fn child(&self, name: &str) -> Self {
        match self {
            PythonDirectory::Tree(path) => {
                let mut path = path.clone();
                path.push(name.to_owned());
                PythonDirectory::Tree(path)
            }
            PythonDirectory::System(path) => PythonDirectory::System(path.join(name)),
            PythonDirectory::Rest => PythonDirectory::Rest,
            PythonDirectory::Stdlib => PythonDirectory::Stdlib,
        }
    }
}

/// what python can import from a directory
#[derive(Default)]
struct PythonListing {
    /// the module files, by the name python imports each as, each with what reads it
    modules: BTreeMap<String, (Form, Origin)>,
    /// the directories, by name, each with the project directories laid out in it
    directories: BTreeMap<String, Vec<SystemPathBuf>>,
}

impl PythonListing {
    fn add_file(&mut self, name: &str, origin: Origin) {
        let Some((module, form)) = imported_file(name) else {
            return;
        };
        match self.modules.get(module) {
            Some((found, _)) if *found <= form => {}
            _ => {
                self.modules.insert(module.to_owned(), (form, origin));
            }
        }
    }
}

/// what python finds of a name in one directory, as `FileFinder.find_spec` finds it
enum Found {
    Package {
        initializer: Origin,
        directory: PythonDirectory,
        projects: Vec<SystemPathBuf>,
    },
    Module(Origin),
    Portion(PythonDirectory),
    Nothing,
}

/// what python imports a name as, from the directories of the path it searches for it, as
/// `PathFinder` imports it
enum Imported {
    /// a module or a package of the tree or `PYTHONPATH`, by the file python runs
    Loaded {
        origin: Origin,
        /// for a package, its directory and the project directories laid out in it
        package: Option<(PythonDirectory, Vec<SystemPathBuf>)>,
    },
    /// a namespace package of these portions, and no others, the standard library's and the
    /// installed packages' where [`PythonDirectory::Rest`] is one
    Namespace(Vec<PythonDirectory>),
    /// a builtin module, which python imports before it searches any directory, of the version
    /// it is one from where the version checked for has none of the name
    Builtin(Option<PythonVersion>),
    /// a module of the standard library's, of the version it is one from where the version
    /// checked for has none of the name, which python imports ahead of the installed packages
    Stdlib(Option<PythonVersion>),
    /// a module of the standard library's python has imported as it starts, before the program
    /// runs, of the version it does so from where the version checked for does not
    Started(Option<PythonVersion>),
    /// what the wheel installs at the top of the directory of the installed packages, where
    /// these distributions installed one of the name too, one overwriting the other's files
    Clash(Box<[DistributionName]>),
    /// a module or package of the standard library or the installed packages, as `by check`
    /// resolves it there, which python finds after nothing in the tree or `PYTHONPATH`
    Installed,
    Nothing,
}

/// what `by check` resolves a name to
enum Checked {
    Unresolved,
    Namespace,
    File {
        path: FilePath,
        package: bool,
        /// from an extra search path or a first-party root
        first: bool,
    },
    Directory {
        path: SystemPathBuf,
        first: bool,
    },
}

impl Checked {
    fn of(db: &dyn Db, module: Option<Module<'_>>) -> Self {
        let Some(module) = module else {
            return Checked::Unresolved;
        };
        let first = module
            .search_path(db)
            .is_some_and(|search_path| search_path.is_extra() || search_path.is_first_party());
        match module {
            Module::Namespace(_) => Checked::Namespace,
            Module::File(_) => match module.file(db) {
                Some(file) => Checked::File {
                    path: file.path(db).clone(),
                    package: module.kind(db) == ModuleKind::Package,
                    first,
                },
                None => Checked::Unresolved,
            },
            Module::Directory(_) => {
                let path = module
                    .search_path(db)
                    .and_then(|search_path| search_path.as_system_path())
                    .map(|root| {
                        let mut path = root.to_path_buf();
                        for component in module.name(db).components() {
                            path.push(component);
                        }
                        path
                    });
                match path {
                    Some(path) => Checked::Directory { path, first },
                    None => Checked::Unresolved,
                }
            }
        }
    }
}

fn is_stub(path: &FilePath) -> bool {
    matches!(path.extension(), Some("pyi" | "byi"))
}

/// what a disagreement leaves python and `by check` to do with the names inside a package
#[derive(Clone)]
enum Agreement {
    /// nothing below the name needs asking about
    Settled,
    /// the two agree on the name, a package to both, and python searches these directories for
    /// the names inside it, none where it finds nothing of a namespace package `by check` reads
    Package(Vec<PythonDirectory>),
    Disagreement,
}

/// what a directory provides a name as
#[derive(Copy, Clone, PartialEq, Eq)]
enum Provision {
    /// a module file, or a symlink to one
    File,
    /// a directory, whose names can be asked about in turn
    Directory,
    /// a symlink to a directory, which can point back up the tree, and which the build never
    /// follows: every module `by check` resolves through it is one the build leaves out by a rule
    LinkedDirectory,
}

struct Walk<'db, 'a> {
    db: &'db dyn Db,
    resolver_environment: ResolverEnvironment<'db>,
    tree: &'a dyn Tree,
    /// every search path, and the project root: no name in another one's directory is its own
    roots: BTreeSet<SystemPathBuf>,
    listings: RefCell<FxHashMap<PythonDirectory, Rc<PythonListing>>>,
    /// what [`Walk::runs_as`] found of each file python runs as each name, where that holds
    /// whichever module python is running already
    runs: RefCell<FxHashMap<(File, ModuleName), Option<Renamed>>>,
    /// each file and name python has run so far for the name [`Walk::renamed_import`] asks about,
    /// with the depth of the shallowest one still running that its answer read (see
    /// [`Walk::runs_as`])
    entered: RefCell<FxHashMap<(File, ModuleName), usize>>,
    /// the keys of `entered` whose answer may yet change: those of the modules still running,
    /// and of each finished one whose answer read a module still running
    ran: RefCell<Vec<(File, ModuleName)>>,
    found: Vec<ShadowedModule>,
    /// whether the names asked about are ones the program imports, of which one the build leaves
    /// out is no less a module of the program for it (see [`Walk::missing`])
    imported: bool,
    /// how python starts the program of a mirror, `None` for an installed wheel's, whose modules
    /// python searches for after the standard library's
    started: Option<Started>,
    /// for an installed wheel, what it is installed beside, `None` for a mirror
    installed: Option<InstalledWheel>,
}

/// a wheel installed into the directory of the installed packages
struct InstalledWheel {
    /// the project's own distribution, which alone may have installed a name the wheel installs
    /// at the top of that directory
    own: Option<DistributionName>,
}

impl Walk<'_, '_> {
    fn listing(&self, directory: &PythonDirectory) -> Rc<PythonListing> {
        if let Some(listing) = self.listings.borrow().get(directory) {
            return Rc::clone(listing);
        }
        let mut listing = PythonListing::default();
        match directory {
            PythonDirectory::Tree(path) => {
                for (name, entry) in self.tree.listing(self.db, path) {
                    match entry {
                        TreeEntry::File(origin) => listing.add_file(&name, origin),
                        TreeEntry::Directory(projects) => {
                            if is_identifier(&name) {
                                listing.directories.insert(name, projects);
                            }
                        }
                    }
                }
            }
            PythonDirectory::System(path) => {
                if let Ok(entries) = directory_listing(self.db, path) {
                    for (name, _) in entries.iter() {
                        if imported_file(name).is_some()
                            && entries.entry_is_file(self.db, path, name)
                        {
                            listing.add_file(name, Origin::File(path.join(name)));
                        } else if is_identifier(name)
                            && entries.entry_is_directory(self.db, path, name)
                        {
                            listing
                                .directories
                                .insert(name.to_owned(), vec![path.join(name)]);
                        }
                    }
                }
            }
            PythonDirectory::Rest | PythonDirectory::Stdlib => {}
        }
        let listing = Rc::new(listing);
        self.listings
            .borrow_mut()
            .insert(directory.clone(), Rc::clone(&listing));
        listing
    }

    fn find(&self, directory: &PythonDirectory, name: &str) -> Found {
        let listing = self.listing(directory);
        let mut portion = None;
        if let Some(projects) = listing.directories.get(name) {
            let package = directory.child(name);
            if let Some((_, initializer)) = self.listing(&package).modules.get("__init__") {
                return Found::Package {
                    initializer: initializer.clone(),
                    directory: package,
                    projects: projects.clone(),
                };
            }
            portion = Some(package);
        }
        if let Some((_, module)) = listing.modules.get(name) {
            return Found::Module(module.clone());
        }
        portion.map_or(Found::Nothing, Found::Portion)
    }

    /// what python imports the module `name`, whose last component is `module`, as, searching
    /// `path` for it: the directories of its parent package, or for a name at the top, the tree,
    /// `PYTHONPATH` and the rest of `sys.path`
    fn import(&self, name: &ModuleName, path: &[PythonDirectory], module: &str) -> Imported {
        let top = name.components().nth(1).is_none();
        if top
            && let Some(version) =
                self.first_version(ruff_python_stdlib::sys::is_builtin_module, name)
        {
            return Imported::Builtin(self.newer(version));
        }
        if top
            && let Some(started) = self.started
            && let Some(version) = self.first_version(started.imported_before(), name)
        {
            return Imported::Started(self.newer(version));
        }
        let mut portions = Vec::new();
        for directory in path {
            if *directory == PythonDirectory::Stdlib {
                // a module of the standard library's, which python imports before a module of its
                // name the installed packages hold
                if top
                    && let Some(version) =
                        self.first_version(ruff_python_stdlib::sys::is_known_standard_library, name)
                {
                    return Imported::Stdlib(self.newer(version));
                }
                continue;
            }
            if *directory == PythonDirectory::Rest {
                // what `by check` resolves the name to in the directories python searches last,
                // where a module or a package comes before the portions found before them
                match Checked::of(
                    self.db,
                    resolve_module_after_first_party(self.db, self.resolver_environment, name),
                ) {
                    Checked::Unresolved => {}
                    Checked::Namespace => portions.push(PythonDirectory::Rest),
                    Checked::File { .. } | Checked::Directory { .. } => return Imported::Installed,
                }
                break;
            }
            let found = self.find(directory, module);
            if top
                && matches!(directory, PythonDirectory::Tree(path) if path.is_empty())
                && matches!(found, Found::Package { .. } | Found::Module(_))
                && let Some(installed) = &self.installed
            {
                let others: Vec<DistributionName> =
                    distribution_index(self.db, self.resolver_environment)
                        .owners_of_top_level(module)
                        .iter()
                        .filter(|owner| installed.own.as_ref() != Some(*owner))
                        .cloned()
                        .collect();
                if !others.is_empty() {
                    return Imported::Clash(others.into_boxed_slice());
                }
            }
            match found {
                Found::Package {
                    initializer,
                    directory,
                    projects,
                } => {
                    return Imported::Loaded {
                        origin: initializer,
                        package: Some((directory, projects)),
                    };
                }
                Found::Module(origin) => {
                    return Imported::Loaded {
                        origin,
                        package: None,
                    };
                }
                Found::Portion(directory) => portions.push(directory),
                Found::Nothing => {}
            }
        }
        if portions.is_empty() {
            Imported::Nothing
        } else {
            Imported::Namespace(portions)
        }
    }

    /// the first version of python the program can run on that `is` says has the top-level module
    /// `name`, `None` for none. a program can run on every version from the one checked for to the
    /// newest, so a name any of them has is one python can take from there
    fn first_version(&self, is: fn(u8, &str) -> bool, name: &ModuleName) -> Option<PythonVersion> {
        let checked = self.resolver_environment.python_version(self.db);
        PythonVersion::iter()
            .filter(|version| *version >= checked)
            .find(|version| is(version.minor, name.as_str()))
    }

    /// `version`, where it is newer than the version checked for, which has none of what it has
    fn newer(&self, version: PythonVersion) -> Option<PythonVersion> {
        (version != self.resolver_environment.python_version(self.db)).then_some(version)
    }

    /// whether python can import a module from `directory` or from a directory below it, which a
    /// directory holding only stubs and data, say, it cannot
    fn holds_module(&self, directory: &PythonDirectory) -> bool {
        let listing = self.listing(directory);
        !listing.modules.is_empty()
            || listing
                .directories
                .keys()
                .any(|name| self.holds_module(&directory.child(name)))
    }

    /// where the module of the file `file` is: its package's directory for an initializer, and
    /// otherwise its directory and name, `None` for a file outside the file system
    fn location(&self, file: &SystemPath) -> Option<SystemPathBuf> {
        let directory = self.tree.canonical(self.db, file.parent()?);
        let name = file.file_name()?;
        let stem = name.split_once('.').map_or(name, |(stem, _)| stem);
        Some(if stem == "__init__" {
            directory
        } else {
            directory.join(stem)
        })
    }

    /// [`ShadowedModule::checked_file`] for `checked`, what `by check` resolves `name` to
    fn checked_file(&self, name: &ModuleName, checked: &Checked) -> Option<SystemPathBuf> {
        match checked {
            Checked::File { path, .. } => path.as_system_path().map(SystemPath::to_path_buf),
            Checked::Directory { path, .. } => self.first_checked_module(path),
            Checked::Namespace => search_paths(
                self.db,
                self.resolver_environment,
                ModuleResolveMode::Typing,
            )
            .filter(|search_path| search_path.is_extra() || search_path.is_first_party())
            .filter_map(|search_path| search_path.as_system_path())
            .find_map(|root| {
                let mut portion = root.to_path_buf();
                for component in name.components() {
                    portion.push(component);
                }
                self.first_checked_module(&portion)
            }),
            Checked::Unresolved => None,
        }
    }

    /// the first source or stub below `directory`, through directories an import can name and
    /// no symlink to one, which can point back up the tree
    fn first_checked_module(&self, directory: &SystemPath) -> Option<SystemPathBuf> {
        let entries = directory_listing(self.db, directory).ok()?;
        let mut subdirectories = Vec::new();
        for (name, file_type) in entries.iter() {
            match file_type {
                FileType::File => {
                    if module_file(name)
                        .is_some_and(|(_, form)| matches!(form, Form::Source | Form::Stub))
                    {
                        return Some(directory.join(name));
                    }
                }
                FileType::Directory if is_identifier(name) => subdirectories.push(name),
                FileType::Directory | FileType::Symlink => {}
            }
        }
        subdirectories
            .into_iter()
            .find_map(|name| self.first_checked_module(&directory.join(name)))
    }

    /// how a module `by check` resolves to `checked`, where python finds nothing of its name,
    /// stands: settled where it is a stub, or the build leaves it out by a rule, which says it is
    /// no module of the program
    fn missing(&self, checked: &Checked) -> Agreement {
        let left_out = match checked {
            // a stub declares a module rather than being one: with nothing of its name where
            // python looks, it declares one the program gets by other means, an extension module
            // built after the project, say, which is no module of the tree to compare
            Checked::File { path, .. } if is_stub(path) => true,
            // a name the program imports is a module of the program however the build lays it
            // out, and one it leaves out is one the built program cannot import
            Checked::File { .. } | Checked::Directory { .. } if self.imported => false,
            Checked::File { path, .. } => path.as_system_path().is_some_and(|path| {
                self.tree
                    .leaves_out(self.db, path, BuildInput::of_file(path))
            }),
            Checked::Directory { path, .. } => {
                self.tree.leaves_out(self.db, path, BuildInput::Directory)
            }
            Checked::Namespace | Checked::Unresolved => false,
        };
        if left_out {
            Agreement::Settled
        } else {
            Agreement::Disagreement
        }
    }

    fn agreement(&self, name: &ModuleName, imported: &Imported, checked: &Checked) -> Agreement {
        match (imported, checked) {
            // the build refuses all but one of them
            (
                Imported::Loaded {
                    origin: Origin::Collision(_),
                    ..
                },
                _,
            ) => Agreement::Disagreement,
            (_, Checked::Unresolved) => Agreement::Settled,
            // `by check` takes it from the standard library or the installed packages too, of
            // whichever version
            (
                Imported::Builtin(_) | Imported::Stdlib(_) | Imported::Started(_),
                Checked::File { first: false, .. } | Checked::Directory { first: false, .. },
            ) => Agreement::Settled,
            (
                Imported::Loaded { origin, package },
                Checked::File {
                    path,
                    package: checked_package,
                    first,
                },
            ) => {
                if package.is_some() != *checked_package {
                    return Agreement::Disagreement;
                }
                let same = match (origin, path.as_system_path()) {
                    (Origin::File(file), Some(path)) => {
                        self.location(file).is_some() && self.location(file) == self.location(path)
                    }
                    (Origin::Initializer(directory), Some(path)) => {
                        Some(self.tree.canonical(self.db, directory)) == self.location(path)
                    }
                    _ => false,
                };
                // a stub of a module root describes what python imports from the tree, which a
                // stub of the standard library or the installed packages does not
                if !(same || is_stub(path) && *first) {
                    return Agreement::Disagreement;
                }
                match package {
                    Some((directory, _)) => Agreement::Package(vec![directory.clone()]),
                    None => Agreement::Settled,
                }
            }
            // a directory package has no initializer `by check` reads: the build writes it an
            // empty one in whichever of the directories laid out in one it is, or it has a
            // compiled one of its own
            (
                Imported::Loaded {
                    origin,
                    package: Some((directory, projects)),
                },
                Checked::Directory { path, .. },
            ) => {
                let path = self.tree.canonical(self.db, path);
                let same = match origin {
                    Origin::Initializer(_) => projects
                        .iter()
                        .any(|project| self.tree.canonical(self.db, project) == path),
                    Origin::File(file) => self.location(file) == Some(path),
                    Origin::Collision(_) => false,
                };
                if same {
                    Agreement::Package(vec![directory.clone()])
                } else {
                    Agreement::Disagreement
                }
            }
            (Imported::Namespace(portions), Checked::Namespace) => {
                Agreement::Package(portions.clone())
            }
            // whatever python then finds of the names inside it is asked about in turn
            (Imported::Nothing, Checked::Namespace) => Agreement::Package(Vec::new()),
            // `by check` takes it from where python does too, having found nothing before it
            (
                Imported::Installed,
                Checked::File { first: false, .. } | Checked::Directory { first: false, .. },
            ) => Agreement::Settled,
            // a stub `by check` reads before it gets to where python finds what it describes
            (
                Imported::Installed,
                Checked::File {
                    path,
                    package,
                    first: true,
                },
            ) if is_stub(path) => {
                let implementation =
                    resolve_real_module_confident(self.db, self.resolver_environment, name);
                match implementation {
                    Some(implementation)
                        if implementation
                            .search_path(self.db)
                            .is_some_and(|search_path| {
                                !search_path.is_extra() && !search_path.is_first_party()
                            })
                            && implementation.kind(self.db).is_package() == *package =>
                    {
                        Agreement::Settled
                    }
                    _ => Agreement::Disagreement,
                }
            }
            (
                Imported::Nothing,
                Checked::File { first: true, .. } | Checked::Directory { first: true, .. },
            ) => self.missing(checked),
            // the namespace package python imports holds no module, only what the build copies
            // beside one, the stubs among it: python imports nothing of it a stub can describe
            // wrongly, and the stub declares a module the program gets by other means, as one
            // with nothing of its name where python looks does
            (
                Imported::Namespace(portions),
                Checked::File {
                    path, first: true, ..
                },
            ) if is_stub(path)
                && portions.iter().all(|portion| {
                    *portion != PythonDirectory::Rest && !self.holds_module(portion)
                }) =>
            {
                Agreement::Settled
            }
            _ => Agreement::Disagreement,
        }
    }

    /// ask about every name `providers` provide below `parent`, the top of the tree when `None`,
    /// which python searches `path` for
    fn level(
        &mut self,
        parent: Option<&ModuleName>,
        providers: &[SystemPathBuf],
        path: &[PythonDirectory],
    ) {
        let mut provided: BTreeMap<String, Vec<(SystemPathBuf, Provision)>> = BTreeMap::new();
        for provider in providers {
            let Ok(entries) = directory_listing(self.db, provider) else {
                continue;
            };
            for (name, file_type) in entries.iter() {
                let entry = provider.join(name);
                let (module, provision) = match module_file(name) {
                    Some(("__init__", _)) => continue,
                    Some((module, _)) if entries.entry_is_file(self.db, provider, name) => {
                        (module, Provision::File)
                    }
                    _ if is_identifier(name)
                        && !self.roots.contains(&entry)
                        && entries.entry_is_directory(self.db, provider, name) =>
                    {
                        let provision = if file_type == FileType::Directory {
                            Provision::Directory
                        } else {
                            Provision::LinkedDirectory
                        };
                        (name, provision)
                    }
                    _ => continue,
                };
                provided
                    .entry(module.to_owned())
                    .or_default()
                    .push((entry, provision));
            }
        }

        for (module, provisions) in provided {
            let Some(name) = ModuleName::new(&module).map(|name| match parent {
                Some(parent) => {
                    let mut qualified = parent.clone();
                    qualified.extend(&name);
                    qualified
                }
                None => name,
            }) else {
                continue;
            };
            let imported = self.import(&name, path, &module);
            if matches!(imported, Imported::Nothing)
                && provisions
                    .iter()
                    .all(|(entry, provision)| self.left_out(entry, *provision))
            {
                continue;
            }
            let checked = Checked::of(
                self.db,
                resolve_module_confident(self.db, self.resolver_environment, &name),
            );
            let inside = match self.agreement(&name, &imported, &checked) {
                Agreement::Settled => continue,
                Agreement::Disagreement => {
                    self.report(name, &imported, &checked);
                    continue;
                }
                Agreement::Package(inside) => inside,
            };
            let mut directories: Vec<SystemPathBuf> = Vec::new();
            for (directory, provision) in &provisions {
                if *provision == Provision::Directory && !directories.contains(directory) {
                    directories.push(directory.clone());
                }
            }
            if inside.is_empty() {
                // python finding nothing there, every module inside one the build leaves out by
                // a rule is one it says is no module of the program
                directories.retain(|directory| {
                    !self
                        .tree
                        .leaves_out(self.db, directory, BuildInput::Directory)
                });
            }
            if !directories.is_empty() {
                self.level(Some(&name), &directories, &inside);
            }
        }
    }

    /// whether the build leaves out what a directory provides a name as, by a rule
    /// ([`Tree::leaves_out`])
    fn left_out(&self, entry: &SystemPath, provision: Provision) -> bool {
        let input = match provision {
            Provision::File => BuildInput::of_file(entry),
            Provision::Directory | Provision::LinkedDirectory => BuildInput::Directory,
        };
        self.tree.leaves_out(self.db, entry, input)
    }

    /// what python imports the module `name` as, importing each package it is in first, searching
    /// `top` for the name at the top
    fn import_through(&self, name: &ModuleName, top: &[PythonDirectory]) -> Imported {
        let mut path = top.to_vec();
        let mut current: Option<ModuleName> = None;
        let mut imported = Imported::Nothing;
        for component in name.components() {
            let Some(component_name) = ModuleName::new(component) else {
                return Imported::Nothing;
            };
            let next = match current.take() {
                Some(mut parent) => {
                    path = match &imported {
                        Imported::Loaded {
                            package: Some((directory, _)),
                            ..
                        } => vec![directory.clone()],
                        Imported::Namespace(portions) => portions.clone(),
                        // python searches the package where `by check` finds it, past the tree
                        Imported::Builtin(_)
                        | Imported::Stdlib(_)
                        | Imported::Started(_)
                        | Imported::Clash(_)
                        | Imported::Installed => vec![PythonDirectory::Rest],
                        Imported::Loaded { package: None, .. } | Imported::Nothing => {
                            return Imported::Nothing;
                        }
                    };
                    parent.extend(&component_name);
                    parent
                }
                None => component_name,
            };
            imported = self.import(&next, &path, component);
            current = Some(next);
        }
        imported
    }

    /// the source file python runs for the module of the project `by check` resolves the name
    /// `checked_name` to as `checked`, where `by check` reads it as another name than `run_as`, the
    /// name python runs it as, with the name it reads it as and whether it is a package's
    /// initializer
    ///
    /// for a stub `by check` reads in place of a source, that is the source beside it
    fn renamed(
        &self,
        run_as: &ModuleName,
        checked_name: &ModuleName,
        checked: &Checked,
    ) -> Option<(File, ModuleName, bool)> {
        let Checked::File {
            path, first: true, ..
        } = checked
        else {
            return None;
        };
        let file = if is_stub(path) {
            let module =
                resolve_real_module_confident(self.db, self.resolver_environment, checked_name)?;
            if !module
                .search_path(self.db)
                .is_some_and(|search_path| search_path.is_first_party() || search_path.is_extra())
            {
                return None;
            }
            module.file(self.db)?
        } else {
            system_path_to_file(self.db, path.as_system_path()?).ok()?
        };
        let module = file_to_module(
            self.db,
            ResolverFile::new(self.db, file, self.resolver_environment),
        )?;
        let checked_as = module.name(self.db);
        (checked_as != run_as)
            .then(|| (file, checked_as.clone(), module.kind(self.db).is_package()))
    }

    /// of the module `name`, which python and `by check` agree on, and `by check` resolves as
    /// `checked`, the first relative import python resolves otherwise than `by check`, as a
    /// disagreement, `None` where it resolves each one as `by check` does
    ///
    /// python resolves a relative import against the package of the name it runs the module as,
    /// and runs the file of `name` as `name`, where `by check` reads it as the name the first of its
    /// search paths holding it gives it: under nested roots, `lib/mod.py` of the roots `.` and
    /// `lib` is `lib.mod` to `by check`, and runs as `mod` for `import mod`, where
    /// `from . import other` finds no package. `top` is the directories python searches for a name
    /// at the top
    fn renamed_import(
        &self,
        name: &ModuleName,
        checked: &Checked,
        top: &[PythonDirectory],
    ) -> Option<ShadowedModule> {
        let (file, checked_as, package) = self.renamed(name, name, checked)?;
        // python imports `name` into a program that has run none of the project yet
        self.entered.borrow_mut().clear();
        self.ran.borrow_mut().clear();
        let (renamed, _) = self.runs_as(file, &checked_as, package, name, top, 0);
        let renamed = renamed?;
        Some(ShadowedModule {
            name: name.clone(),
            checked: Resolution::of(checked),
            imported: Import::Renamed(Box::new(renamed)),
            checked_file: self.checked_file(name, checked),
        })
    }

    /// the first relative import python resolves otherwise than `by check` running `file`, which
    /// `by check` reads as `checked_as`, as `run_as`, in the order python runs them: a module python
    /// runs as another name through one, which runs before the rest of the file, is asked about in
    /// turn, and one python has run already is one an import takes as it is, as python takes it
    ///
    /// `depth` is how many modules python is running around this one. the second of the pair is
    /// the depth of the shallowest module still running that the answer read: an answer that read
    /// one is what python does with that module part run, and differs where python runs this one
    /// first, so only an answer that read none is kept for every name the walk asks about. in
    /// `lib/pkg/a.py` importing `b` and then failing, with `b` importing `a`, `pkg.b` read while
    /// `pkg.a` runs finds nothing, while `import pkg.b` runs `a` and fails
    fn runs_as(
        &self,
        file: File,
        checked_as: &ModuleName,
        package: bool,
        run_as: &ModuleName,
        top: &[PythonDirectory],
        depth: usize,
    ) -> (Option<Renamed>, usize) {
        let key = (file, run_as.clone());
        if let Some(found) = self.runs.borrow().get(&key) {
            return (found.clone(), usize::MAX);
        }
        // a module python has run, or is running, is one an import takes as it is. had it failed,
        // so would the import that ran it
        if let Some(&read) = self.entered.borrow().get(&key) {
            return (None, read);
        }
        let position = self.ran.borrow().len();
        self.entered.borrow_mut().insert(key.clone(), depth);
        self.ran.borrow_mut().push(key.clone());
        let (found, read) =
            self.first_renamed_import(file, checked_as, package, run_as, top, depth + 1);
        let ran = self.ran.borrow_mut().split_off(position);
        let mut entered = self.entered.borrow_mut();
        if read >= depth {
            // what this one ran, it ran whole: where it found nothing, nothing it ran can find
            // anything, whichever runs first
            let mut runs = self.runs.borrow_mut();
            for each in ran {
                if found.is_none() || each == key {
                    runs.insert(each.clone(), found.clone());
                }
                entered.insert(each, usize::MAX);
            }
            (found, usize::MAX)
        } else {
            // what this one ran read a module still running, through this one if not directly
            for each in &ran {
                if let Some(each_read) = entered.get_mut(each) {
                    *each_read = (*each_read).min(read);
                }
            }
            self.ran.borrow_mut().extend(ran);
            (found, read)
        }
    }

    /// [`Self::runs_as`], once for each file and name
    fn first_renamed_import(
        &self,
        file: File,
        checked_as: &ModuleName,
        package: bool,
        run_as: &ModuleName,
        top: &[PythonDirectory],
        depth: usize,
    ) -> (Option<Renamed>, usize) {
        let mut read = usize::MAX;
        let resolver_file = ResolverFile::new(self.db, file, self.resolver_environment);
        let importing = ImportingFile::ResolverFile(resolver_file);
        for relative in relative_imports(self.db, resolver_file) {
            // one `by check` cannot resolve is `unresolved-import`'s to report
            let Ok(mut checked_name) =
                ModuleName::from_identifier_parts(self.db, importing, None, relative.level)
            else {
                continue;
            };
            let renamed = |outcome| Renamed {
                file: file.path(self.db).clone(),
                run_as: run_as.clone(),
                checked_as: checked_as.clone(),
                statement: relative.statement.clone(),
                outcome,
            };
            let mut python_name = match python_relative(run_as, package, relative.level) {
                Ok(base) => base,
                Err(failure) => return (Some(renamed(RenamedImport::Fails(failure))), read),
            };
            // python imports each package below the one it is relative to, then the module, then
            // each name it imports that is a submodule
            let mut names = Vec::new();
            for component in relative.module.iter().flat_map(ModuleName::components) {
                let Some(component) = ModuleName::new(component) else {
                    continue;
                };
                python_name.extend(&component);
                checked_name.extend(&component);
                names.push((python_name.clone(), checked_name.clone()));
            }
            for imported in &relative.names {
                let (mut python_name, mut checked_name) =
                    (python_name.clone(), checked_name.clone());
                python_name.extend(imported);
                checked_name.extend(imported);
                names.push((python_name, checked_name));
            }
            for (python_name, checked_name) in names {
                let imported = self.import_through(&python_name, top);
                let resolved = Checked::of(
                    self.db,
                    resolve_module_confident(self.db, self.resolver_environment, &checked_name),
                );
                if matches!(
                    self.agreement(&checked_name, &imported, &resolved),
                    Agreement::Disagreement
                ) {
                    let imported = Import::of(&imported);
                    // where python takes the name `by check` reads as it takes this one, the
                    // disagreement is that name's own, which is asked about at the file's imports
                    if imported == Import::of(&self.import_through(&checked_name, top)) {
                        continue;
                    }
                    return (
                        Some(renamed(RenamedImport::Imports {
                            python: python_name,
                            imported,
                            checked: checked_name,
                            resolved: Resolution::of(&resolved),
                        })),
                        read,
                    );
                }
                if let Some((next, next_checked_as, next_package)) =
                    self.renamed(&python_name, &checked_name, &resolved)
                {
                    let (found, next_read) = self.runs_as(
                        next,
                        &next_checked_as,
                        next_package,
                        &python_name,
                        top,
                        depth,
                    );
                    read = read.min(next_read);
                    if found.is_some() {
                        return (found, read);
                    }
                }
            }
        }
        (None, read)
    }

    fn report(&mut self, name: ModuleName, imported: &Imported, checked: &Checked) {
        let checked_file = self.checked_file(&name, checked);
        self.found
            .push(ShadowedModule::new(name, imported, checked, checked_file));
    }
}

/// every module name `by check` resolves to another module than python, importing from `tree`
/// followed by `PYTHONPATH`, the standard library and the installed packages, would import, or
/// that python would fail to import, as the module docs describe, in name order
///
/// `project_root` is the directory the build lays out a file below no module root relative to.
/// the walk lists the directories of the names it asks about, and never follows a symlink to a
/// directory, which can point back up the tree
pub fn shadowed_modules(
    db: &dyn Db,
    resolver_environment: ResolverEnvironment<'_>,
    project_root: Option<&SystemPath>,
    search: PythonSearch<'_>,
    tree: &dyn Tree,
) -> Box<[ShadowedModule]> {
    let (mut walk, providers, path) =
        walk_of(db, resolver_environment, project_root, search, tree, false);
    walk.level(None, &providers, &path);
    walk.found.into_boxed_slice()
}

/// every name of `imported`, the modules the program imports, and every package an import of
/// one imports first, that `by check` resolves to another module than python, importing from
/// `tree` as [`shadowed_modules`] says, would import, or that python would fail to import, in the
/// order they are first imported
///
/// [`shadowed_modules`] asks about the names the project provides, and leaves out a module the
/// build leaves out by a rule, which says it is no module of the program, and the names below a
/// directory that is itself a search path, which it provides to that search path instead. a name
/// the program imports is a module of the program however the build lays it out: one the build
/// leaves out, as one the project's configuration excludes, or lays out under another name, as
/// a module of a module root below another, `src/inner/mod.by` of the roots `src` and
/// `src/inner`, which the build lays out as `mod` while `by check` reads `import inner.mod` too,
/// is one the built program cannot import
///
/// a name the two agree on is one where python resolves each relative import of its module as
/// `by check` does, running the module as that name
pub fn shadowed_imports(
    db: &dyn Db,
    resolver_environment: ResolverEnvironment<'_>,
    project_root: Option<&SystemPath>,
    search: PythonSearch<'_>,
    tree: &dyn Tree,
    imported: impl IntoIterator<Item = ModuleName>,
) -> Box<[ShadowedModule]> {
    let (mut walk, _, top) = walk_of(db, resolver_environment, project_root, search, tree, true);
    // what each name asked about leaves python to search for the names inside it, `None` where
    // nothing below it needs asking about
    let mut asked: FxHashMap<ModuleName, Option<Vec<PythonDirectory>>> = FxHashMap::default();
    // the namespace packages `by check` reads where python finds nothing, which the names below
    // them are asked about in turn: one the program imports itself is a module it cannot import
    let mut nowhere: FxHashMap<ModuleName, (Imported, Checked)> = FxHashMap::default();
    let mut reported: BTreeSet<ModuleName> = BTreeSet::new();
    for name in imported {
        if let Some((python, checked)) = nowhere.get(&name)
            && reported.insert(name.clone())
        {
            walk.report(name.clone(), python, checked);
        }
        let mut path = top.clone();
        let mut qualified: Option<ModuleName> = None;
        let last = name.components().count();
        for (index, component) in name.components().enumerate() {
            let Some(component_name) = ModuleName::new(component) else {
                break;
            };
            let current = match &qualified {
                Some(parent) => {
                    let mut current = parent.clone();
                    current.extend(&component_name);
                    current
                }
                None => component_name,
            };
            let inside = match asked.get(&current) {
                Some(inside) => inside.clone(),
                None => {
                    let python = walk.import(&current, &path, component);
                    let checked = Checked::of(
                        db,
                        resolve_module_confident(db, resolver_environment, &current),
                    );
                    let agreement = walk.agreement(&current, &python, &checked);
                    // a module the two agree on runs as the name python imports it as
                    let renamed = match agreement {
                        Agreement::Disagreement => None,
                        Agreement::Settled | Agreement::Package(_) => {
                            walk.renamed_import(&current, &checked, &top)
                        }
                    };
                    let inside = match (agreement, renamed) {
                        (_, Some(renamed)) => {
                            reported.insert(current.clone());
                            walk.found.push(renamed);
                            None
                        }
                        (Agreement::Settled, None) => None,
                        (Agreement::Disagreement, None) => {
                            reported.insert(current.clone());
                            walk.report(current.clone(), &python, &checked);
                            None
                        }
                        (Agreement::Package(inside), None) => {
                            if matches!(python, Imported::Nothing)
                                && matches!(checked, Checked::Namespace)
                            {
                                if index + 1 == last && reported.insert(current.clone()) {
                                    walk.report(current.clone(), &python, &checked);
                                }
                                nowhere.insert(current.clone(), (python, checked));
                            }
                            Some(inside)
                        }
                    };
                    asked.insert(current.clone(), inside.clone());
                    inside
                }
            };
            let Some(inside) = inside else {
                break;
            };
            path = inside;
            qualified = Some(current);
        }
    }
    walk.found.into_boxed_slice()
}

/// the walk [`shadowed_modules`] and [`shadowed_imports`] ask with, with the directories that
/// provide the top-level names and the directories python searches for them
fn walk_of<'db, 'a>(
    db: &'db dyn Db,
    resolver_environment: ResolverEnvironment<'db>,
    project_root: Option<&SystemPath>,
    search: PythonSearch<'_>,
    tree: &'a dyn Tree,
    imported: bool,
) -> (Walk<'db, 'a>, Vec<SystemPathBuf>, Vec<PythonDirectory>) {
    let python_path = resolver_environment.search_paths(db).python_path();
    let mut providers: Vec<SystemPathBuf> = Vec::new();
    let mut roots = BTreeSet::new();
    for search_path in search_paths(db, resolver_environment, ModuleResolveMode::Typing) {
        let Some(path) = search_path.as_system_path() else {
            continue;
        };
        roots.insert(path.to_path_buf());
        // python searches a directory of `PYTHONPATH` too, as `by check` does, after the tree:
        // a name only it provides is read from it by both, as one of the installed packages is
        if (search_path.is_extra() || search_path.is_first_party() || search_path.is_editable())
            && !python_path
                .iter()
                .any(|directory| directory.as_path() == path)
            && !providers.iter().any(|provider| provider.as_path() == path)
        {
            providers.push(path.to_path_buf());
        }
    }
    if let Some(project_root) = project_root {
        roots.insert(project_root.to_path_buf());
        // `by check` never searches it, unless it is a root
        if !providers
            .iter()
            .any(|provider| provider.as_path() == project_root)
        {
            providers.push(project_root.to_path_buf());
        }
    }
    // a wheel installs what its packaging roots provide, and nothing else of the project
    if let PythonSearch::Wheel {
        roots: packaging, ..
    } = search
    {
        providers = packaging.to_vec();
    }
    let path = python_search_path(db, resolver_environment, project_root, search, python_path);
    let walk = Walk {
        db,
        resolver_environment,
        tree,
        roots,
        listings: RefCell::default(),
        runs: RefCell::default(),
        entered: RefCell::default(),
        ran: RefCell::default(),
        found: Vec::new(),
        imported,
        started: match search {
            PythonSearch::Mirror { started, .. } => Some(started),
            PythonSearch::Wheel { .. } => None,
        },
        installed: match search {
            PythonSearch::Mirror { .. } => None,
            PythonSearch::Wheel { distribution, .. } => Some(InstalledWheel {
                own: distribution.cloned(),
            }),
        },
    };
    (walk, providers, path)
}

/// the directories of the project a program of a mirror is given on `PYTHONPATH` by `by run` and
/// by the launcher a build writes, as [`PythonSearch::Mirror`] says python searches them
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MirrorSearchPath {
    /// the extra paths of the project's configuration inside the project, which the checker reads
    /// first: ahead of the program's own `PYTHONPATH`
    pub extra: Vec<SystemPathBuf>,
    /// the first-party roots, which the checker reads after `PYTHONPATH`: behind the program's own
    /// entries
    pub roots: Vec<SystemPathBuf>,
}

/// the [`MirrorSearchPath`] of the project rooted at `project_root`, each kind in the order the
/// checker reads it: of the search paths inside the project the configuration gives, those the
/// checker reads ahead of the standard library, whatever `PYTHONPATH` repeats of them, which the
/// program is given by whatever starts it. an editable install is none of them: its `.pth` puts it
/// among the installed packages, where the checker reads it too
pub fn mirror_search_path(
    db: &dyn Db,
    resolver_environment: ResolverEnvironment<'_>,
    project_root: &SystemPath,
) -> MirrorSearchPath {
    let mut found = MirrorSearchPath::default();
    for search_path in resolver_environment.search_paths(db).configured() {
        let Some(system) = search_path.as_system_path() else {
            continue;
        };
        if !system.starts_with(project_root)
            || found
                .extra
                .iter()
                .chain(&found.roots)
                .any(|known| known.as_path() == system)
        {
            continue;
        }
        if search_path.is_extra() {
            found.extra.push(system.to_path_buf());
        } else if search_path.is_first_party() {
            found.roots.push(system.to_path_buf());
        }
    }
    found
}

/// the names of the directories from `project_root` down to `path`, the directory of a mirror of
/// the project `path` is laid out at, `None` for a path outside the project
pub fn below_root(project_root: &SystemPath, path: &SystemPath) -> Option<Vec<String>> {
    let relative = path.strip_prefix(project_root).ok()?;
    Some(
        relative
            .components()
            .map(|component| component.as_str().to_owned())
            .collect(),
    )
}

/// the directories python searches for a top-level name, in order, for the project laid out as
/// `search` says: `PYTHONPATH` being `python_path`
fn python_search_path(
    db: &dyn Db,
    resolver_environment: ResolverEnvironment<'_>,
    project_root: Option<&SystemPath>,
    search: PythonSearch<'_>,
    python_path: &[SystemPathBuf],
) -> Vec<PythonDirectory> {
    let mut path = Vec::new();
    match (search, project_root) {
        (PythonSearch::Wheel { .. }, _) => {
            path.extend(python_path.iter().cloned().map(PythonDirectory::System));
            path.push(PythonDirectory::Stdlib);
            path.push(PythonDirectory::Tree(Vec::new()));
        }
        (PythonSearch::Mirror { head, .. }, Some(project_root)) => {
            let in_tree = |path: &SystemPath| -> PythonDirectory {
                match below_root(project_root, path) {
                    Some(relative) => PythonDirectory::Tree(relative),
                    None => PythonDirectory::System(path.to_path_buf()),
                }
            };
            let mirror = mirror_search_path(db, resolver_environment, project_root);
            // an entry of the program's own `PYTHONPATH` that is one of the project's search paths
            // is that directory of the mirror, whose `.by` modules python imports there too
            let is_search_path = |entry: &SystemPath| {
                mirror
                    .extra
                    .iter()
                    .chain(&mirror.roots)
                    .any(|known| known.as_path() == entry)
            };
            // python puts the head first, then `PYTHONPATH`: the extra paths of the project's
            // configuration, the program's own entries, then the module roots
            let directories = head
                .map(in_tree)
                .into_iter()
                .chain(mirror.extra.iter().map(|path| in_tree(path)))
                .chain(python_path.iter().map(|entry| {
                    if is_search_path(entry) {
                        in_tree(entry)
                    } else {
                        PythonDirectory::System(entry.clone())
                    }
                }))
                .chain(mirror.roots.iter().map(|path| in_tree(path)));
            for directory in directories {
                if !path.contains(&directory) {
                    path.push(directory);
                }
            }
        }
        _ => {
            path.push(PythonDirectory::Tree(Vec::new()));
            path.extend(python_path.iter().cloned().map(PythonDirectory::System));
        }
    }
    path.push(PythonDirectory::Rest);
    path
}

/// the directory python puts at the head of `sys.path` running the project file `path`, where
/// `by check` reads it as a script: a file below no first-party root and no extra search path is no
/// module an import of `by check` can name, and runs only as python runs a script, with its own
/// directory at the head. `None` for a file below one, which runs as a module, with the project root
/// at the head
pub fn script_head<'a>(
    db: &dyn Db,
    resolver_environment: ResolverEnvironment<'_>,
    path: &'a SystemPath,
) -> Option<&'a SystemPath> {
    let is_module = search_paths(db, resolver_environment, ModuleResolveMode::Typing)
        .filter(|search_path| search_path.is_first_party() || search_path.is_extra())
        .filter_map(|search_path| search_path.as_system_path())
        .any(|root| path.starts_with(root));
    if is_module { None } else { path.parent() }
}

/// every module the program a script runs imports, with the import statement of the script it is
/// imported through: what the script imports, and what each module it imports of the project's
/// first-party roots and extra search paths imports in turn, a package before the modules inside
/// it, as python imports them, in the order first imported
///
/// the imports of a module of the standard library or the installed packages are not followed:
/// what `by check` reads of one is a stub, or a source python may not run as it reads it
pub fn program_imports(
    db: &dyn Db,
    resolver_environment: ResolverEnvironment<'_>,
    script: File,
) -> Vec<(ModuleName, TextRange)> {
    let mut found = Vec::new();
    let mut seen: FxHashSet<File> = FxHashSet::from_iter([script]);
    let mut queue: VecDeque<(File, Option<TextRange>)> = VecDeque::from([(script, None)]);
    while let Some((file, through)) = queue.pop_front() {
        for (name, range) in imported_names(db, resolver_environment, file) {
            let through = through.unwrap_or(range);
            let mut qualified: Option<ModuleName> = None;
            for component in name.components() {
                let Some(component) = ModuleName::new(component) else {
                    break;
                };
                let current = match qualified {
                    Some(mut parent) => {
                        parent.extend(&component);
                        parent
                    }
                    None => component,
                };
                if let Some(module) = resolve_module_confident(db, resolver_environment, &current)
                    && module.search_path(db).is_some_and(|search_path| {
                        search_path.is_first_party() || search_path.is_extra()
                    })
                    && let Some(imported) = module.file(db)
                    && seen.insert(imported)
                {
                    queue.push_back((imported, Some(through)));
                }
                qualified = Some(current);
            }
            found.push((name, through));
        }
    }
    found
}

/// every module an import statement of `file` that the program can run names, with the statement:
/// the module of an `import`, and of a `from ... import`, a relative one resolved against `file`,
/// with each name it imports from it, which is a submodule where `by check` resolves one, at any
/// depth of the file, in source order
pub fn imported_names(
    db: &dyn Db,
    resolver_environment: ResolverEnvironment<'_>,
    file: File,
) -> Vec<(ModuleName, TextRange)> {
    let importing = ImportingFile::File(file, resolver_environment);
    let python_file = PythonFile::new(db, file, resolver_environment.python_version(db));
    let parsed = parsed_module(db, python_file).load(db);
    let mut found = Vec::new();
    RuntimeImports(|stmt: &Stmt| match stmt {
        Stmt::Import(import) => {
            for alias in &import.names {
                if let Some(name) = ModuleName::new(&alias.name) {
                    found.push((name, import.range()));
                }
            }
        }
        Stmt::ImportFrom(import) => {
            if let Ok(module) = ModuleName::from_import_statement(db, importing, import) {
                found.push((module.clone(), import.range()));
                for alias in &import.names {
                    if let Some(submodule) = ModuleName::new(&alias.name) {
                        let mut name = module.clone();
                        name.extend(&submodule);
                        found.push((name, import.range()));
                    }
                }
            }
        }
        _ => {}
    })
    .visit_body(parsed.suite());
    found
}

/// a relative `from ... import` of a module file
#[derive(Debug, PartialEq, Eq, get_size2::GetSize)]
struct RelativeImport {
    level: u32,
    /// the module after the dots, `None` for `from . import name`
    module: Option<ModuleName>,
    /// the names it imports, each a submodule where there is one of the name, none for `*`
    names: Box<[ModuleName]>,
    /// the statement, as a clause: `from . import other`
    statement: Box<str>,
}

/// every relative import statement of `file` the program can run, at any depth of the file, in
/// source order, as [`imported_names`] reads them
///
/// a check of a module that imports the file asks for them, and asks again only where they change
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn relative_imports<'db>(db: &'db dyn Db, file: ResolverFile<'db>) -> Box<[RelativeImport]> {
    let resolver_environment = file.environment(db);
    let file = file.file(db);
    let python_file = PythonFile::new(db, file, resolver_environment.python_version(db));
    let parsed = parsed_module(db, python_file).load(db);
    let mut found = Vec::new();
    RuntimeImports(|stmt: &Stmt| {
        let Stmt::ImportFrom(import) = stmt else {
            return;
        };
        if import.level == 0 {
            return;
        }
        let module = match import.module.as_deref().map(ModuleName::new) {
            Some(Some(module)) => Some(module),
            Some(None) => return,
            None => None,
        };
        let aliases = import
            .names
            .iter()
            .map(|alias| match &alias.asname {
                Some(asname) => format!("{} as {asname}", alias.name),
                None => alias.name.to_string(),
            })
            .collect::<Vec<_>>();
        let statement = format!(
            "from {}{} import {}",
            ".".repeat(import.level as usize),
            import.module.as_deref().unwrap_or_default(),
            aliases.join(", ")
        )
        .into_boxed_str();
        found.push(RelativeImport {
            level: import.level,
            module,
            names: import
                .names
                .iter()
                .filter_map(|alias| ModuleName::new(&alias.name))
                .collect(),
            statement,
        });
    })
    .visit_body(parsed.suite());
    found.into_boxed_slice()
}

/// calls its function with every import statement the program can run, at any depth: all but
/// those of a clause the program never runs, as `TYPE_CHECKING` is false to it, which are one of
/// `TYPE_CHECKING`, and every clause after one of `not TYPE_CHECKING`, which the program takes
struct RuntimeImports<F>(F);

impl<'ast, F: FnMut(&'ast Stmt)> StatementVisitor<'ast> for RuntimeImports<F> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        match stmt {
            Stmt::Import(_) | Stmt::ImportFrom(_) => (self.0)(stmt),
            Stmt::If(node) => {
                let mut after_not = is_not_type_checking_condition(&node.test);
                if !is_type_checking_condition(&node.test) {
                    self.visit_body(&node.body);
                }
                for clause in &node.elif_else_clauses {
                    let type_checking = match &clause.test {
                        Some(test) if is_type_checking_condition(test) => true,
                        Some(test) if is_not_type_checking_condition(test) => {
                            let type_checking = after_not;
                            after_not = true;
                            type_checking
                        }
                        _ => after_not,
                    };
                    if !type_checking {
                        self.visit_body(&clause.body);
                    }
                }
            }
            _ => walk_stmt(self, stmt),
        }
    }
}

/// the package python resolves a relative import `level` packages up against, in the module
/// python runs as `run_as`, a package's initializer where `package`
///
/// python resolves it against the package the module is in, which for a package's initializer
/// is the package itself, and fails where the module is in no package, or where the import goes
/// above the top-level package
fn python_relative(
    run_as: &ModuleName,
    package: bool,
    level: u32,
) -> Result<ModuleName, RelativeFailure> {
    let mut base = if package {
        run_as.clone()
    } else {
        run_as.parent().ok_or(RelativeFailure::NoPackage)?
    };
    for _ in 1..level {
        base = base.parent().ok_or(RelativeFailure::BeyondTop)?;
    }
    Ok(base)
}

/// why python fails a relative import
#[derive(Copy, Clone, Debug, PartialEq, Eq, get_size2::GetSize)]
enum RelativeFailure {
    /// the module is in no package, as a top-level module is not
    NoPackage,
    /// the import goes above the top-level package
    BeyondTop,
}

/// what `by check` resolves a [`ShadowedModule`] to
#[derive(Clone, Debug, PartialEq, Eq, get_size2::GetSize)]
pub enum Resolution {
    /// a module file: a source or a stub, a package's initializer among them
    File(FilePath),
    /// a directory package, which has no initializer
    Directory(SystemPathBuf),
    Namespace,
    /// nothing: `by check` reports an import of it as unresolved
    Unresolved,
}

impl Resolution {
    fn of(checked: &Checked) -> Self {
        match checked {
            Checked::File { path, .. } => Resolution::File(path.clone()),
            Checked::Directory { path, .. } => Resolution::Directory(path.clone()),
            Checked::Namespace => Resolution::Namespace,
            Checked::Unresolved => Resolution::Unresolved,
        }
    }

    /// what `by check` does with the name `name`, as a clause
    pub fn describe(&self, name: &str) -> String {
        match self {
            Resolution::File(path) if is_stub(path) => {
                format!("`by check` resolves {name} to the stub `{path}`")
            }
            Resolution::File(path) => format!("`by check` resolves {name} to `{path}`"),
            Resolution::Directory(path) => {
                format!("`by check` resolves {name} to the package `{path}`")
            }
            Resolution::Namespace => format!("`by check` resolves {name} to a namespace package"),
            Resolution::Unresolved => format!("`by check` cannot resolve {name}"),
        }
    }
}

/// what python, importing from the tree, imports a [`ShadowedModule`] as
#[derive(Clone, Debug, PartialEq, Eq, get_size2::GetSize)]
pub enum Import {
    /// the module or package of this file, laid out from it or outside the tree
    File(SystemPathBuf),
    /// the package of the directory, which the build writes the initializer of
    Package(SystemPathBuf),
    /// one of these files, which the build lays out at one path
    Collision(Box<[SystemPathBuf]>),
    Namespace,
    /// the builtin module of the name, which python imports before it searches any directory, of
    /// the version of python it is one from where the version checked for has none
    Builtin(Option<PythonVersion>),
    /// the standard library's module of the name, which python imports ahead of the installed
    /// packages, of the version of python it is one from where the version checked for has none
    Stdlib(Option<PythonVersion>),
    /// the standard library's module of the name, which python has imported as it starts, before
    /// the program runs, of the version of python it does so from where the version checked for
    /// does not
    Started(Option<PythonVersion>),
    /// what the wheel installs into the directory of the installed packages, where these
    /// distributions installed one of the name too
    Clash(Box<[DistributionName]>),
    /// what the standard library or the installed packages provide, for nothing in the tree or
    /// `PYTHONPATH`
    Installed,
    /// nothing: the import fails
    Nothing,
    /// the module file `by check` resolves it to, which python runs as a name `by check` does not
    /// read the file as, where a relative import resolves otherwise, of the file or of one python
    /// runs as another name through one
    Renamed(Box<Renamed>),
}

/// a module file python runs as another name than `by check` reads it as, with a relative import
/// of it that python resolves otherwise
#[derive(Clone, Debug, PartialEq, Eq, get_size2::GetSize)]
pub struct Renamed {
    file: FilePath,
    /// the name python runs it as
    run_as: ModuleName,
    /// the name `by check` reads it as
    checked_as: ModuleName,
    /// the relative import, as a clause
    statement: Box<str>,
    outcome: RenamedImport,
}

/// what python does with a relative import of a [`Renamed`] module
#[derive(Clone, Debug, PartialEq, Eq, get_size2::GetSize)]
enum RenamedImport {
    Fails(RelativeFailure),
    /// it imports `python`, which python imports as `imported`, while `by check` reads it as an
    /// import of `checked`, which it resolves as `resolved`
    Imports {
        python: ModuleName,
        imported: Import,
        checked: ModuleName,
        resolved: Resolution,
    },
}

impl Import {
    /// what python does with the name `name`, as a clause
    pub fn describe(&self, name: &ModuleName) -> String {
        match self {
            Import::File(path) => format!("python imports `{name}` from `{path}`"),
            Import::Package(path) => format!("python imports `{name}` as the package `{path}`"),
            Import::Collision(paths) => {
                let mut files = String::new();
                for (index, path) in paths.iter().enumerate() {
                    if index > 0 {
                        files.push_str(if index + 1 == paths.len() {
                            " and "
                        } else {
                            ", "
                        });
                    }
                    let _ = write!(files, "`{path}`");
                }
                format!(
                    "python imports `{name}` from one of {files}, which the build lays out at one \
                     path"
                )
            }
            Import::Namespace => format!("python imports `{name}` as a namespace package"),
            Import::Builtin(since) => format!(
                "python imports the builtin module `{name}`{}, before it searches any directory",
                from_version(*since)
            ),
            Import::Started(since) => format!(
                "python has imported the standard library's module `{name}` as it starts{}, \
                 before the program runs",
                since.map_or_else(String::new, |since| format!(" on python {since}"))
            ),
            Import::Clash(owners) => {
                let mut names = String::new();
                for (index, owner) in owners.iter().enumerate() {
                    if index > 0 {
                        names.push_str(if index + 1 == owners.len() {
                            " and "
                        } else {
                            ", "
                        });
                    }
                    let _ = write!(names, "`{owner}`");
                }
                format!(
                    "the wheel installs `{name}` into the directory of the installed packages, \
                     where the distribution {names} installed one of the name too, and installing \
                     one overwrites the other's files"
                )
            }
            Import::Stdlib(since) => format!(
                "python imports the standard library's module `{name}`{}, ahead of the installed \
                 packages",
                from_version(*since)
            ),
            Import::Installed => format!(
                "python finds no `{name}` in the tree or `PYTHONPATH`, and imports the one the \
                 standard library or the installed packages provide"
            ),
            Import::Nothing => format!("python finds no `{name}` to import"),
            Import::Renamed(renamed) => {
                let Renamed {
                    file,
                    run_as,
                    checked_as,
                    statement,
                    outcome,
                } = &**renamed;
                let runs = format!(
                    "python imports `{name}`, and runs `{file}` as the module `{run_as}`, which \
                     `by check` reads as `{checked_as}`: there `{statement}`"
                );
                match outcome {
                    RenamedImport::Fails(RelativeFailure::NoPackage) => {
                        format!("{runs} fails, as the module is in no package")
                    }
                    RenamedImport::Fails(RelativeFailure::BeyondTop) => {
                        format!("{runs} fails, as it goes above the top-level package")
                    }
                    RenamedImport::Imports {
                        python,
                        imported,
                        checked,
                        resolved,
                    } => format!(
                        "{runs} imports `{python}`, and {}, while {}",
                        imported.describe(python),
                        resolved.describe(&format!("`{checked}`"))
                    ),
                }
            }
        }
    }

    fn of(imported: &Imported) -> Self {
        match imported {
            Imported::Loaded { origin, .. } => match origin {
                Origin::File(file) => Import::File(file.clone()),
                Origin::Initializer(directory) => Import::Package(directory.clone()),
                Origin::Collision(files) => Import::Collision(files.clone()),
            },
            Imported::Namespace(_) => Import::Namespace,
            Imported::Builtin(since) => Import::Builtin(*since),
            Imported::Stdlib(since) => Import::Stdlib(*since),
            Imported::Started(since) => Import::Started(*since),
            Imported::Clash(owners) => Import::Clash(owners.clone()),
            Imported::Installed => Import::Installed,
            Imported::Nothing => Import::Nothing,
        }
    }
}

/// of a module python has from the version `since` on, which the version checked for has not, a
/// clause saying so, and nothing for one it has
fn from_version(since: Option<PythonVersion>) -> String {
    since.map_or_else(String::new, |since| {
        format!(", which python {since} and later have")
    })
}

/// how python searches a mirror of the project with `$head` at the head of `sys.path`, as a clause
macro_rules! mirror_import_rule {
    ($head:literal) => {
        concat!(
            "python searches the directory at the head of `sys.path`, ",
            $head,
            ", ahead of the project's search paths, which `by run` and the build's launcher put on \
             `PYTHONPATH` in the order `by check` reads them, and in each directory it imports a \
             package before a module of one name and a module before a namespace package, and \
             never reads a stub"
        )
    };
}

/// how python searches a mirror of the project a module of it runs from, as a clause
pub const MIRROR_IMPORT_RULE: &str = mirror_import_rule!("the project root for a module run");

/// how python searches a mirror of the project a script of it runs from, as a clause
pub const SCRIPT_IMPORT_RULE: &str = mirror_import_rule!("the script's own directory");

/// how python searches an installed wheel of the project, as a clause
pub const WHEEL_IMPORT_RULE: &str = "a wheel installs the packages of the project's packaging roots, \
    and the namespace packages it declares there, into one directory among the installed packages, which python searches after `PYTHONPATH` and \
    the standard library, and ships no module outside a package, and in each directory python \
    imports a package before a module of one name and a module before a namespace package, and \
    never reads a stub";

/// how python resolves a relative import of a module it runs as another name than `by check` reads
/// it as, as a clause
const RENAMED_IMPORT_RULE: &str = "python resolves a relative import against the package of \
    the name it imports the module as, and `by check` against the package of the name the first of \
    its search paths holding the module's file gives it";

/// a module name `by check` resolves to another module than python imports from the tree the
/// build lays the project out in
#[derive(Debug, PartialEq, Eq, get_size2::GetSize)]
pub struct ShadowedModule {
    name: ModuleName,
    checked: Resolution,
    imported: Import,
    /// a module file of what `by check` resolves the name to, as [`Self::checked_file`] says
    checked_file: Option<SystemPathBuf>,
}

impl ShadowedModule {
    fn new(
        name: ModuleName,
        imported: &Imported,
        checked: &Checked,
        checked_file: Option<SystemPathBuf>,
    ) -> Self {
        Self {
            name,
            checked: Resolution::of(checked),
            imported: Import::of(imported),
            checked_file,
        }
    }

    /// what is wrong with the module, as the predicate of a sentence about it
    pub fn wrong(&self) -> &'static str {
        match &self.imported {
            Import::Renamed(renamed) => match renamed.outcome {
                RenamedImport::Fails(_)
                | RenamedImport::Imports {
                    imported: Import::Nothing,
                    ..
                } => "fails to import",
                RenamedImport::Imports { .. } => "imports another module",
            },
            _ => "resolves to another module",
        }
    }

    /// how python imports what it does, as a clause: `rule`, how it searches for a name, but for
    /// a relative import of a module python runs as another name than `by check` reads it as
    pub fn rule(&self, rule: &'static str) -> &'static str {
        match &self.imported {
            Import::Renamed(_) => RENAMED_IMPORT_RULE,
            _ => rule,
        }
    }

    /// what puts it right, as an imperative clause
    pub fn remedy(&self) -> &'static str {
        match &self.imported {
            Import::Renamed(_) => {
                "import the module as `by check` reads it, or make its relative import absolute"
            }
            _ => "rename, move or remove one of them",
        }
    }

    pub fn name(&self) -> &ModuleName {
        &self.name
    }

    pub fn checked(&self) -> &Resolution {
        &self.checked
    }

    pub fn imported(&self) -> &Import {
        &self.imported
    }

    /// the module files python imports in place of what `by check` resolves, which `by check`
    /// reads: a source module or initializer, laid out from the project or of `PYTHONPATH`
    pub fn imported_files(&self) -> Vec<&SystemPath> {
        let checked = match &self.checked {
            Resolution::File(path) => path.as_system_path(),
            _ => None,
        };
        let files: &[SystemPathBuf] = match &self.imported {
            Import::File(file) => std::slice::from_ref(file),
            Import::Collision(files) => files,
            _ => &[],
        };
        files
            .iter()
            .map(SystemPathBuf::as_path)
            .filter(|file| Some(*file) != checked)
            .filter(|file| {
                file.file_name()
                    .and_then(module_file)
                    .is_some_and(|(_, form)| form == Form::Source)
            })
            .collect()
    }

    /// a module file of what `by check` resolves the name to: the module file it resolves it
    /// to, or for a package without an initializer the first source or stub inside it, in a
    /// portion `by check` searches first for a namespace package
    pub fn checked_file(&self) -> Option<&SystemPath> {
        self.checked_file.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use ruff_db::system::SystemPathBuf;

    use super::{Form, LaidOutTree, Origin, Tree, TreeEntry, imported_file, module_file};
    use crate::testing::{TestCase, TestCaseBuilder};

    use Form::{Bytecode, Extension, Source, Stub};

    /// a directory of the tree lists each directory below it with the project directories laid
    /// out in it, which for an initializer the build writes is the directory package itself
    #[test]
    fn a_laid_out_tree_lists_the_project_directories_of_each_directory() {
        let TestCase { db, .. } = TestCaseBuilder::new().build();
        let mut tree = LaidOutTree::new(|_, _| false);
        let path = |path: &str| path.split('/').map(str::to_owned).collect::<Vec<_>>();
        tree.add(
            path("app/core/a.py"),
            Origin::File(SystemPathBuf::from("/p/src/app/core/a.by")),
        );
        tree.add(
            path("app/core/b.py"),
            Origin::File(SystemPathBuf::from("/p/lib/app/core/b.py")),
        );
        tree.add(
            path("app/__init__.py"),
            Origin::Initializer(SystemPathBuf::from("/p/src/app")),
        );
        tree.add(
            path("main.py"),
            Origin::File(SystemPathBuf::from("/p/main.by")),
        );

        let directories =
            |listing: &std::collections::BTreeMap<String, TreeEntry>, name: &str| match listing
                .get(name)
            {
                Some(TreeEntry::Directory(directories)) => directories
                    .iter()
                    .map(|directory| directory.as_str().to_owned())
                    .collect::<Vec<_>>(),
                _ => panic!("`{name}` is a directory"),
            };
        let top = tree.listing(&db, &[]);
        assert_eq!(
            directories(&top, "app"),
            ["/p/src/app", "/p/lib/app"].map(str::to_owned)
        );
        assert!(matches!(top.get("main.py"), Some(TreeEntry::File(_))));
        let app = tree.listing(&db, &path("app"));
        assert_eq!(
            directories(&app, "core"),
            ["/p/src/app/core", "/p/lib/app/core"].map(str::to_owned)
        );
        assert!(matches!(
            app.get("__init__.py"),
            Some(TreeEntry::File(Origin::Initializer(_)))
        ));
    }

    /// python imports no stub and no basedpython source, only the python the build makes of it
    #[test]
    fn python_imports_no_stub_or_basedpython_source() {
        assert_eq!(imported_file("a.py"), Some(("a", Source)));
        assert_eq!(imported_file("a.pyc"), Some(("a", Bytecode)));
        assert_eq!(imported_file("a.abi3.so"), Some(("a", Extension)));
        assert_eq!(imported_file("a.by"), None);
        assert_eq!(imported_file("a.byi"), None);
        assert_eq!(imported_file("a.pyi"), None);
    }

    #[test]
    fn a_module_is_named_as_python_imports_it() {
        assert_eq!(module_file("a.py"), Some(("a", Source)));
        assert_eq!(module_file("a.by"), Some(("a", Source)));
        assert_eq!(module_file("a.pyi"), Some(("a", Stub)));
        assert_eq!(module_file("a.byi"), Some(("a", Stub)));
        assert_eq!(module_file("a.pyc"), Some(("a", Bytecode)));
        assert_eq!(
            module_file("a.cpython-313-darwin.so"),
            Some(("a", Extension))
        );
        assert_eq!(
            module_file("a.cpython-313t-x86_64-linux-gnu.so"),
            Some(("a", Extension))
        );
        assert_eq!(module_file("a.cp313-win_amd64.pyd"), Some(("a", Extension)));
        assert_eq!(module_file("a.abi3.so"), Some(("a", Extension)));
        assert_eq!(module_file("a.so"), Some(("a", Extension)));
        assert_eq!(module_file("a.pyd"), Some(("a", Extension)));
        assert_eq!(module_file("a.b.so"), None);
        assert_eq!(module_file("a.b.pyd"), None);
        assert_eq!(module_file("a.abi3.pyd"), None);
        assert_eq!(module_file("a.b.cpython-313-darwin.so"), None);
        assert_eq!(module_file("a.b.py"), None);
        assert_eq!(module_file("a-b.py"), None);
        assert_eq!(module_file("a.json"), None);
        assert_eq!(module_file("py.typed"), None);
        assert_eq!(module_file(".py"), None);
    }
}
