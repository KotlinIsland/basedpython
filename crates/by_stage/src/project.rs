//! Which files a build is made of, and the db it reads them through.
//!
//! One answer to "what is this project", shared by every command that writes a
//! tree. A build that disagreed with `by check` about which files are in the
//! project reports errors for files the project deliberately excludes — and, when
//! this was first written, wrote nothing for them either. So the file set is the
//! project's own (`Project::files`), narrowed only by things a *build* has to
//! exclude and a check does not: a hidden directory holding copies, and the
//! directory this build writes to. Every tree a build already wrote carries a
//! manifest, and the project leaves those out itself — see
//! [`ty_project::build_output`].
//!
//! It lives here rather than in the `by` binary because the language server needs
//! the same answers. A single file re-staged into a build tree has to land where
//! the whole-tree build would have put it and be transpiled the way the whole-tree
//! build would have transpiled it, and the only way to guarantee that is for there
//! to be one implementation of each.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::ops::Deref;
use std::panic::RefUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use ruff_db::system::{OsSystem, System, SystemPath, SystemPathBuf};
use ruff_python_ast::PythonVersion;
use ruff_ranged_value::RangedValue;
use ty_module_resolver::UNBUILT_DIRECTORIES;
use ty_project::metadata::PackagingEnvironment;
use ty_project::metadata::options::{EnvironmentOptions, Options, Rules};
use ty_project::metadata::python_version::SupportedPythonVersion;
use ty_project::metadata::value::RelativePathBuf;
use ty_project::{Db, ProjectDatabase, ProjectMetadata, UseUv, UvWorkspace};
use ty_python_semantic::UserPackages;
use ty_python_semantic::lint::Level;

/// Everything needed to build a project db a second time.
///
/// The transpiler asks for one when a pre-pass rewrites the source it hands to
/// phase 0: it then serves the rewritten file out of that db, keeping the
/// project's metadata, search paths and sibling files. The rebuilt db must be
/// independent of the one this command uses — see
/// [`by_transforms::RebuildProject`].
pub struct Rebuilder {
    metadata: ProjectMetadata,
    root: SystemPathBuf,
    included: Vec<SystemPathBuf>,
    /// the environment variables the project is read with as a command pinned them, see
    /// [`PinnedVariables`]
    pinned: PinnedVariables,
}

impl Rebuilder {
    /// A rebuilder for a project read from `metadata` at `root`, narrowed to the
    /// sources a command is about to emit.
    ///
    /// What the whole-tree commands hold: they resolved the project themselves
    /// and know which files they are checking, so `included` is that set rather
    /// than the whole project. Beside `for_project` rather than in place
    /// of it, because the two callers know genuinely different things — one has a
    /// db and nothing else, the other has the list and has not built a db yet.
    pub fn for_sources(
        metadata: ProjectMetadata,
        root: SystemPathBuf,
        included: Vec<SystemPathBuf>,
    ) -> Self {
        Self {
            metadata,
            root,
            included,
            pinned: PinnedVariables::new(),
        }
    }

    /// A rebuilder for the project `db` holds, able to serve any file the
    /// project claims.
    ///
    /// The whole-tree commands narrow `included` to the sources they are about to
    /// emit, because that is also the set they check. A caller that arrived here
    /// holding only a db — the language server, re-staging one file — has no such
    /// list, and an empty one is exactly right: the project reads it as "the root",
    /// which is the whole project. The rebuilt db exists to resolve the file's
    /// *imports*, and narrowing it to the one file under the transpiler would
    /// resolve none of them.
    pub(crate) fn for_project(db: &ProjectDatabase) -> Self {
        Self {
            metadata: db.project().metadata(db).clone(),
            root: db.project().root(db).to_path_buf(),
            included: Vec::new(),
            pinned: PinnedVariables::new(),
        }
    }

    /// A rebuilder for a project assembled by hand.
    ///
    /// `by transpile <file>` is the caller: it discovers a project around one file
    /// and narrows it to that file, which is neither what [`build_project_db`]
    /// produces nor what `for_project` does. The three ways of arriving at
    /// a rebuilder stay one type, so a transpile reached from any of them resolves
    /// its imports the same way.
    pub fn new(
        metadata: ProjectMetadata,
        root: SystemPathBuf,
        included: Vec<SystemPathBuf>,
    ) -> Self {
        Self {
            metadata,
            root,
            included,
            pinned: PinnedVariables::new(),
        }
    }

    pub fn rebuild(&self) -> Box<dyn ty_python_semantic::Db> {
        Box::new(self.rebuild_database())
    }

    /// the same project with `extra`, the directory of a `by repl` session's module, one of its
    /// first-party roots too, searched after its own
    ///
    /// a session's module lives outside the project, and the checker reads a module as the
    /// project's own code only from a first-party root: a `sealed` class declared in a session
    /// can be subclassed in the session, as in any module of the project, only once the
    /// session's module is first-party
    ///
    /// no build lays the session's module out, and python runs it as the session rather than
    /// importing it, so `shadowed-first-party-module`, which would report a module of a root no
    /// build lays out, is off. the session's module is the only module the session checks, and
    /// its own name the only one the rule could report there: a source root outside the
    /// project, which the rule would report an import from, as no build lays it out either, is
    /// left out, so that what the session imports from it is as unresolved as python finds it
    #[must_use]
    pub fn with_session_root(&self, extra: &SystemPath) -> Self {
        let db = self.rebuild_database();
        let search_paths = db.project().program(&db).search_paths(&db);
        let project_root = db.project().root(&db);
        let mut roots: Vec<RelativePathBuf> = search_paths
            .project_first_party_roots()
            .map(RelativePathBuf::cli)
            .collect();
        roots.push(RelativePathBuf::cli(extra));
        // an added source root inside the project is spelled from its root
        let laid_out_source_roots: Vec<SystemPathBuf> = search_paths
            .source_roots()
            .iter()
            .filter(|root| root.starts_with(project_root))
            .cloned()
            .collect();
        let mut metadata = self.metadata.clone();
        metadata.set_source_roots(laid_out_source_roots, project_root);
        metadata.apply_override_options(Options {
            environment: Some(EnvironmentOptions {
                root: Some(roots),
                ..EnvironmentOptions::default()
            }),
            rules: Some(without_shadowed_modules()),
            ..Options::default()
        });
        Self {
            metadata,
            root: self.root.clone(),
            included: self.included.clone(),
            pinned: self.pinned.clone(),
        }
    }

    /// the project's db built again, and not frozen: what a caller holds that goes on
    /// changing an input after the build, as a `by repl` session changes its module with
    /// every input
    ///
    /// unlike [`project_database`], it reads a misconfigured project with defaults in place of
    /// what the configuration gets wrong rather than refusing it
    pub fn rebuild_database(&self) -> ProjectDatabase {
        // the project is one a db already holds, and a refusal would have come when that db was
        // built. the language server holds a db for a misconfigured project too, read this way
        let mut db = ProjectDatabase::use_defaults(
            self.metadata.clone(),
            OsSystem::with_env_vars(&self.root, self.pinned.clone()),
        );
        register_checkers(&mut db);
        db.project()
            .set_included_paths(&mut db, self.included.clone());
        db
    }
}

/// reads what surrounds the project into `metadata`, as `by check` reads it: the user-level
/// configuration, and, where uv manages the project (`project-manager.project` or `TY_UV`), the uv
/// workspace the project at `path` is a member of, whose root is then the project's unless the
/// project configures ty itself
///
/// one path for every command, because a command that read less than the check analyses
/// another project than the one the check reported on
pub fn read_surrounding_configuration(
    metadata: &mut ProjectMetadata,
    path: &SystemPath,
    system: &dyn System,
) -> anyhow::Result<()> {
    metadata.apply_configuration_files(system)?;
    read_uv_workspace(metadata, path, system)
}

/// the half of [`read_surrounding_configuration`] after the user-level configuration: the uv
/// workspace the project at `path` is a member of, where uv manages the project
///
/// apart for the language server, which reads the user-level configuration into a project it
/// could not discover, to fall back on, but asks uv about none
pub fn read_uv_workspace(
    metadata: &mut ProjectMetadata,
    path: &SystemPath,
    system: &dyn System,
) -> anyhow::Result<()> {
    if metadata.project_uses_uv() {
        let workspace = UvWorkspace::discover(path, system);
        metadata.apply_uv_workspace(system, workspace)?;
    }
    Ok(())
}

/// `metadata` with the uv integrations `TY_UV` turns on or off, as `by check` reads them: uv's
/// workspace discovery, and whether a PEP 723 script's environment is synced with uv, which takes
/// precedence over `project-manager.script`
#[must_use]
pub fn with_uv_mode(metadata: ProjectMetadata, system: &dyn System) -> ProjectMetadata {
    let Some(use_uv) = UseUv::from_system(system) else {
        return metadata;
    };
    let mut metadata = metadata;
    metadata.apply_override_options(Options::from_uv_mode(Some(RangedValue::cli(use_uv))));
    metadata
}

/// the project at `path`, read as `by check` reads it: its own configuration, the uv integrations
/// [`with_uv_mode`] reads, and what [`read_surrounding_configuration`] reads around it
pub fn discover_project(path: &SystemPath, system: &dyn System) -> anyhow::Result<ProjectMetadata> {
    let metadata = ProjectMetadata::discover(path, system)
        .with_context(|| format!("failed to discover project at {path}"))?;
    let mut metadata = with_uv_mode(metadata, system);
    read_surrounding_configuration(&mut metadata, path, system)?;
    Ok(metadata)
}

/// `shadowed-first-party-module` off, for a project that no build lays out
fn without_shadowed_modules() -> Rules {
    Rules::from_iter([(
        RangedValue::cli("shadowed-first-party-module".to_owned()),
        RangedValue::cli(Level::Ignore),
    )])
}

/// the packages a program is checked against, those of the python it runs on
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedAgainst {
    /// the interpreter, or the environment holding it, as `by check --python` takes one
    pub environment: SystemPathBuf,
    /// those of its user's own, where the interpreter searches them for its user
    pub user_packages: Option<UserPackages>,
}

/// a project discovered once, for every database a command builds of it and every option it
/// reads from it
///
/// discovering the project is reading its configuration, the user-level one among it, and where
/// uv manages the project (`project-manager.project` or `TY_UV`), asking uv about its workspace. a
/// command that discovered it again for each answer it took from it paid for that each time, and
/// two discoveries need not agree: the configuration or the workspace can change in between
#[derive(Clone)]
pub struct DiscoveredProject {
    metadata: ProjectMetadata,
    /// the system it was read through, which starts in the directory it was discovered from,
    /// canonical, with the environment variables a command pinned answered
    /// as pinned (see [`PinnedVariables`]), which its databases read through too: every
    /// environment variable reading the project asks for is asked of it, and recorded there
    system: OsSystem,
}

impl DiscoveredProject {
    /// this project for a command that lays nothing out, and writes the python of each source
    /// beside it
    ///
    /// `shadowed-first-party-module` is about the project as a build lays it out, and would report
    /// a source and the python an earlier run made of it as two modules of one name
    #[must_use]
    pub fn transpiled_in_place(mut self) -> Self {
        self.metadata.apply_override_options(Options {
            rules: Some(without_shadowed_modules()),
            ..Options::default()
        });
        self
    }

    /// the project around `start`, read as [`discover_project`] reads it
    ///
    /// `start` is canonicalized first, so that the project root and every path under it are
    /// spelled the way the files the project claims are: a file's search path is recognised as
    /// first-party only where the root is a prefix of it, and on windows `canonicalize` expands
    /// the short (`RUNNER~1`) components an un-canonicalized root keeps. `dunce` drops the
    /// `\\?\` verbatim prefix `std::fs::canonicalize` adds there whenever the path means the same
    /// thing without it, so the paths in the db, and those a traceback or sourcemap later shows,
    /// are spelled as a user spells them. a path that needs the prefix (one longer than 260
    /// characters, or naming a reserved device or ending in a dot) keeps it
    pub fn discover(start: &Path) -> anyhow::Result<Self> {
        Self::discover_pinned(
            start,
            PinnedVariables::new(),
            &UserConfigDirectory::FromEnvironment,
        )
    }

    /// [`Self::discover`], reading the project with the environment variables `pinned` as a
    /// command pinned them, whatever this process's environment holds, and the user's
    /// configuration looked for where `user_config_directory` says
    fn discover_pinned(
        start: &Path,
        pinned: PinnedVariables,
        user_config_directory: &UserConfigDirectory,
    ) -> anyhow::Result<Self> {
        let canonical = dunce::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
        let cwd = SystemPath::from_std_path(&canonical)
            .with_context(|| format!("non-utf8 path: {}", canonical.display()))?
            .to_path_buf();
        let system = OsSystem::with_env_vars(&cwd, pinned);
        let system = match user_config_directory {
            UserConfigDirectory::Pinned(directory) => {
                system.pinning_user_config_directory(directory.clone())
            }
            UserConfigDirectory::FromEnvironment => system,
        };
        let metadata = discover_project(&cwd, &system)?;
        Ok(Self { metadata, system })
    }

    /// the same project with the first-party module roots `roots` besides its own, as
    /// `--source-root` names them, a relative one taken from `relative_to`, see
    /// [`ProjectMetadata::set_source_roots`]
    #[must_use]
    pub fn with_source_roots<P: AsRef<SystemPath>>(
        mut self,
        roots: impl IntoIterator<Item = P>,
        relative_to: &SystemPath,
    ) -> Self {
        self.metadata.set_source_roots(roots, relative_to);
        self
    }

    /// the same project, checked as its build backend packages it in `environment`, see
    /// [`ProjectMetadata::set_packaging_environment`]
    #[must_use]
    pub fn packaged_in(mut self, environment: PackagingEnvironment) -> Self {
        self.metadata.set_packaging_environment(environment);
        self
    }

    pub fn metadata(&self) -> &ProjectMetadata {
        &self.metadata
    }

    pub fn root(&self) -> &SystemPath {
        self.metadata.root()
    }
}

/// a db for the project `metadata` describes, as `by check` builds its own: a misconfigured
/// project is refused, rather than read with defaults in place of what it gets wrong, and the db
/// checks with what [`register_checkers`] registers
pub fn project_database<S>(metadata: ProjectMetadata, system: S) -> anyhow::Result<ProjectDatabase>
where
    S: System + Send + Sync + RefUnwindSafe + 'static,
{
    let mut db = ProjectDatabase::fallible(metadata, system)?;
    register_checkers(&mut db);
    Ok(db)
}

/// registers on `db` what `by check` checks a project with beside the type checker: django's
/// checks, whose templates are checked alongside the python files, and what its routes get
/// wrong is folded into the python files' own diagnostics. they also name the settings module
/// a setting takes its type from, so a db without them infers another type for it. a project
/// without django registers a checker that answers with nothing, and pays nothing
pub fn register_checkers(db: &mut ProjectDatabase) {
    db.set_checker(Arc::new(ty_ide::DjangoChecker));
}

/// where reading a project looks for the user's configuration
enum UserConfigDirectory {
    /// where the environment says, as `by check` looks
    FromEnvironment,
    /// in the directory a command reproducing another process's reading found it in, none for
    /// none, whatever the environment now says
    Pinned(Option<SystemPathBuf>),
}

/// environment variables a project is read with as a command pins them, whatever the process's
/// environment holds, `None` for one pinned unset: what a command reproducing another process's
/// check of the project, which recorded them, reads it with
pub type PinnedVariables = BTreeMap<String, Option<String>>;

/// A project db, the `(source_path, File)` pairs for the `.by` files it was
/// built for, the canonical project root every one of those paths is rooted at,
/// and the means to build the same project again.
///
/// The root is handed back rather than re-derived by each caller: `canonicalize`
/// and `current_dir` do not agree on every platform — on windows the first
/// expands a short (`RUNNER~1`) component the second keeps — so a caller that
/// re-derived it would find none of the db's paths under it.
pub type ProjectBuild = (
    FrozenProjectDatabase,
    Vec<(PathBuf, ruff_db::files::File)>,
    Rebuilder,
    PathBuf,
);

/// a project db for a command that runs once, whose inputs are frozen
///
/// it hands out only a shared [`ProjectDatabase`], because salsa panics on a write to a frozen
/// input and a write needs the db by `&mut`. a clone of that handle can still be written
/// through, and panics the same way
pub struct FrozenProjectDatabase(ProjectDatabase);

impl Deref for FrozenProjectDatabase {
    type Target = ProjectDatabase;

    fn deref(&self) -> &ProjectDatabase {
        &self.0
    }
}

/// `path` with the links of its directory resolved, as a project's files are, and its own name
/// kept: a source that is a link to another file is a module of its own, as a `.py` that is one is
/// to python, found and named by its own name
pub(crate) fn resolved_directory(path: &Path) -> PathBuf {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => dunce::canonicalize(parent)
            .map_or_else(|_| path.to_path_buf(), |parent| parent.join(name)),
        _ => dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()),
    }
}

/// the sources `build`, `run` and `transpile` claim: a `.py` beside a `.by`
/// is that file's own output, so writing beside it again would be circular
pub const BY_SOURCES: &[&str] = &["by", "byi"];

/// what `compile` claims. it lowers the `.by` *and* the `.py` ast — one
/// lowering, told apart by [`by_irbuild::Language`] — and emits into an
/// output directory rather than beside the source, so a `.py` is an input. a
/// `.byi` is claimed for the tree, which writes it as a `.pyi`, and is never
/// compiled itself
///
/// [`by_irbuild::Language`]: https://docs.rs/by_irbuild
pub const COMPILABLE_SOURCES: &[&str] = &["by", "byi", "py"];

/// non-hidden directories skipped when walking a project (see
/// [`may_contain_sources`]): virtual envs, caches, and build outputs — none
/// are first-party source. hidden directories are skipped wholesale
const NON_SOURCE_DIRS: &[&str] = &[
    ".venv",
    "venv",
    "env",
    ".env",
    "site-packages",
    "__pycache__",
    ".git",
    ".tox",
    ".mypy_cache",
    ".ruff_cache",
    ".pytest_cache",
    "build",
    "dist",
    "node_modules",
    "out",
    // rust's build directory, which a basedpython project has whenever it also
    // has an extension crate — and which the build would otherwise copy in full
    "target",
];

/// Whether `path` sits inside a hidden or build-output directory under `root`: one of the
/// [`UNBUILT_DIRECTORIES`], which are the [`NON_SOURCE_DIRS`] entries that ty's own `src.exclude`
/// defaults don't already drop.
///
/// This runs over files that have *already* passed the project's file filter,
/// so for a name ty excludes by default — `venv`, `dist`, `node_modules`, `.tox`, … — a file
/// can only have reached it because the configuration deliberately re-included the directory
/// with a negated pattern, which `src.exclude` documents as the way to override a default.
/// Re-dropping such a file here would quietly undo that, and it's why a project could not
/// compile a module of its own that happens to live in a directory named `venv`.
///
/// What's left are the names ty has no default opinion about, where this walk is the only
/// thing keeping a dependency tree or a build output out of the emitted set, and which no
/// negated pattern takes back. They are held in `ty_module_resolver`, because the checker's rule
/// for a package without an initializer has to know them too: the build never writes an
/// initializer for a directory it never lays out. The unfiltered [`NON_SOURCE_DIRS`] still
/// applies to [`may_contain_sources`], which walks the file system directly and never sees the
/// project configuration at all.
pub(crate) fn is_hidden_within(path: &Path, root: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    relative
        .parent()
        .into_iter()
        .flat_map(Path::components)
        .filter_map(|component| component.as_os_str().to_str())
        .any(|name| name.starts_with('.') || UNBUILT_DIRECTORIES.contains(&name))
}

/// Whether a project walk may descend into this entry: hidden directories
/// (`.claude`, `.git`, `.venv`, …) and `NON_SOURCE_DIRS` never hold
/// first-party source. The walk root itself is always entered, even when the
/// project directory happens to be hidden.
pub fn may_contain_sources(entry: &walkdir::DirEntry) -> bool {
    if entry.depth() == 0 || !entry.file_type().is_dir() {
        return true;
    }
    entry
        .file_name()
        .to_str()
        .is_some_and(|name| !name.starts_with('.') && !NON_SOURCE_DIRS.contains(&name))
}

/// Every file under `root` whose extension is one of `extensions`, skipping
/// non-source directories and symlinks.
pub fn source_files(root: &Path, extensions: &[&str]) -> Vec<PathBuf> {
    walkdir::WalkDir::new(root)
        .into_iter()
        .filter_entry(may_contain_sources)
        .filter_map(Result::ok)
        .filter(|e| {
            !e.path_is_symlink()
                && e.path()
                    .extension()
                    .and_then(OsStr::to_str)
                    .is_some_and(|x| extensions.contains(&x))
        })
        .map(walkdir::DirEntry::into_path)
        .collect()
}

/// Build a db of `project`, returning it alongside the
/// `(source_path, File)` pair for every source the *project* claims whose
/// extension is in `extensions`
/// — the same set `by check` walks, so `src.exclude` and the ignore files it
/// honours apply here too — and the means to build the same project again.
pub fn build_project_db(
    project: &DiscoveredProject,
    extensions: &[&str],
    output: Option<&Path>,
) -> anyhow::Result<ProjectBuild> {
    build_project_db_for(project, extensions, output, None, None, None)
}

/// [`build_project_db`], checking the project against the packages `python` names rather than
/// those the project's configuration and discovery would find, and analysing it at
/// `python_version` rather than at the version the project declares
///
/// what runs a program decides which packages it imports, so a command that runs the program on
/// an interpreter it was told about has to check it against that interpreter's packages: checked
/// against another environment, an import the program will find is reported as unresolved, and
/// one it will not find passes
///
/// and it decides which branch of a `sys.version_info` test binds a name, so code compiled for
/// one interpreter has to be analysed at that interpreter's version: analysed at another, a
/// value is laid out as the branch the interpreter never takes binds it
///
/// given `only`, the project claims those of its files and no others, as `by check <files>`
/// claims the files it is given. the rest of the project still resolves, so an import of a
/// sibling reads the sibling, but the sibling is not the project's to check: the checker runs
/// its lints in a file the project claims, and a lint in a sibling reads further code of its
/// own, which a command about the named files has no use for
pub fn build_project_db_for(
    project: &DiscoveredProject,
    extensions: &[&str],
    output: Option<&Path>,
    python: Option<&CheckedAgainst>,
    python_version: Option<PythonVersion>,
    only: Option<&[PathBuf]>,
) -> anyhow::Result<ProjectBuild> {
    let system = project.system.clone();
    let python_version = python_version
        .map(|version| {
            SupportedPythonVersion::try_from(version).map_err(|version| {
                anyhow::anyhow!("ty cannot analyse a project at python {version}")
            })
        })
        .transpose()?;
    let project_metadata = metadata_checked_against(project, python, python_version);

    // the project is the project wherever the command was run from. rooting this
    // at the working directory instead means `by run` inside `tests/` transpiles
    // `tests/` and nothing else, and then cannot find the module it was asked to
    // run — the same mistake as looking for `.venv` beside the caller rather than
    // beside the project
    let canonical_root = dunce::canonicalize(project_metadata.root().as_std_path())
        .unwrap_or_else(|_| PathBuf::from(project_metadata.root().as_str()));
    let sys_root = SystemPath::from_std_path(&canonical_root)
        .with_context(|| format!("non-utf8 path: {}", canonical_root.display()))?;

    let only: Option<Vec<SystemPathBuf>> = only
        .map(|only| {
            only.iter()
                .map(|path| {
                    SystemPath::from_std_path(path)
                        .map(SystemPath::to_path_buf)
                        .with_context(|| format!("non-utf8 path: {}", path.display()))
                })
                .collect()
        })
        .transpose()?;

    let metadata = project_metadata.clone();
    let mut db = project_database(project_metadata, system)?;
    // an input like any other, so it is set before the freeze below
    if let Some(only) = only {
        db.project().set_included_paths(&mut db, only);
    }
    // what `by check` does to its db, for the same reasons: the command runs once and changes
    // no input, so salsa need not record a dependency on each one, and every parsed syntax
    // tree is kept until it exits rather than evicted, a trade only a short-lived db should
    // make. the freeze reaches only files indexed after it, so it comes before the sources
    // are read
    ruff_db::disable_eviction(&mut db);
    db.freeze_open_files();
    db.freeze();

    let mut sources = project_sources(&db, extensions, &canonical_root, output);
    // the walk is over a hash set, so order is arbitrary; emit deterministically
    sources.sort_by(|(a, _), (b, _)| a.cmp(b));

    let included: Vec<SystemPathBuf> = sources
        .iter()
        .filter_map(|(path, _)| SystemPath::from_std_path(path).map(SystemPath::to_path_buf))
        .collect();
    let rebuilder = Rebuilder {
        metadata,
        root: sys_root.to_path_buf(),
        included,
        pinned: project.system.env_vars().clone(),
    };
    Ok((
        FrozenProjectDatabase(db),
        sources,
        rebuilder,
        canonical_root,
    ))
}

/// The sources a build claims out of a db that already exists.
///
/// The project's own file set — the one `by check` walks, so `src.exclude` and
/// the ignore files it honours apply here too. A build that disagreed with the
/// check about which files are in the project reports errors for files the
/// project deliberately excludes, and (before this) wrote nothing.
///
/// Separate from [`build_project_db`] so that a caller holding a db it did not
/// build — the language server's, which is warm and must not be rebuilt — asks
/// the same question and gets the same answer.
pub(crate) fn project_sources(
    db: &ProjectDatabase,
    extensions: &[&str],
    root: &Path,
    output: Option<&Path>,
) -> Vec<(PathBuf, ruff_db::files::File)> {
    db.project()
        .files(db)
        .into_iter()
        .filter(|file| {
            file.path(db)
                .extension()
                .is_some_and(|x| extensions.contains(&x))
        })
        .filter_map(|file| {
            let path = file.path(db).as_system_path()?;
            Some((path.as_std_path().to_path_buf(), file))
        })
        // a hidden directory (`.claude/worktrees`, `.venv`, …) holds copies and
        // dependencies, not this project's sources — emitting them would write
        // a parallel tree nobody asked for
        .filter(|(path, _)| !is_hidden_within(path, root))
        // nor is the directory this build writes to. it holds a copy of every
        // `.by` source this build is about to read, and reading those instead
        // would build the project into itself, one directory deeper each time.
        // a tree a build finished carries a manifest and is never among the
        // project's files to begin with, whatever `--out` called it; this is for
        // the one this run was told to write to, which may not have one yet
        .filter(|(path, _)| output.is_none_or(|output| !path.starts_with(output)))
        .collect()
}

/// the project `by run` runs, with the `.by` sources it stages, checked against the packages
/// `python` names as `build_project_db_for` takes one
///
/// a project with no `.by` source runs as python runs it: nothing of it is transpiled, and a `.by`
/// added while it runs is transpiled as one added to any other project is
pub fn build_run_project_db(
    project: &DiscoveredProject,
    python: Option<&CheckedAgainst>,
) -> anyhow::Result<ProjectBuild> {
    build_project_db_for(project, BY_SOURCES, None, python, None, None)
}

/// the project checked as [`build_run_project_db`] has it checked, against the packages `python`
/// names, without reading which files are its sources
pub fn run_project_database(
    project: &DiscoveredProject,
    python: Option<&CheckedAgainst>,
) -> anyhow::Result<ProjectDatabase> {
    project_database(
        metadata_checked_against(project, python, None),
        project.system.clone(),
    )
}

/// the configuration of `project`, checked against the packages `python` names at the version
/// `python_version`, each `None` for the project's own
fn metadata_checked_against(
    project: &DiscoveredProject,
    python: Option<&CheckedAgainst>,
    python_version: Option<SupportedPythonVersion>,
) -> ProjectMetadata {
    let mut metadata = project.metadata.clone();
    metadata.set_user_packages(python.and_then(|python| python.user_packages.clone()));
    if python.is_some() || python_version.is_some() {
        metadata.apply_override_options(Options {
            environment: Some(EnvironmentOptions {
                python: python.map(|python| RelativePathBuf::cli(&python.environment)),
                python_version: python_version.map(RangedValue::cli),
                ..EnvironmentOptions::default()
            }),
            ..Options::default()
        });
    }
    metadata
}

/// [`build_run_project_db`] as a run recorded it: the project `by run` started in `cwd` ran,
/// checked against the packages `python` names, with the environment variables `pinned`, the
/// user's configuration directory `user_config_directory`, `None` for none, and the source roots
/// `source_roots`, as the run had them rather than as this process has them
pub(crate) fn build_recorded_run_project_db(
    cwd: &Path,
    python: Option<&CheckedAgainst>,
    pinned: PinnedVariables,
    user_config_directory: Option<SystemPathBuf>,
    source_roots: &[SystemPathBuf],
) -> anyhow::Result<ProjectBuild> {
    let project = DiscoveredProject::discover_pinned(
        cwd,
        pinned,
        &UserConfigDirectory::Pinned(user_config_directory),
    )?;
    // the run recorded them absolute, so that no directory they are taken from changes them
    let root = project.root().to_path_buf();
    build_run_project_db(&project.with_source_roots(source_roots, &root), python)
}

/// The project's first-party module roots, longest first, as absolute paths.
///
/// These are the directories a module name is resolved against — for a
/// src-layout project, `src/` before the project root. Only roots inside the
/// project are kept: an emitted tree can only mirror what is being built.
pub fn module_roots(db: &ProjectDatabase, cwd: &Path) -> Vec<PathBuf> {
    let Some(project_root) = SystemPath::from_std_path(cwd) else {
        return Vec::new();
    };
    let mut roots: Vec<PathBuf> = ty_module_resolver::placement_roots(
        db,
        db.project().program(db).resolver_environment(db),
        project_root,
    )
    .into_iter()
    .map(SystemPathBuf::into_std_path_buf)
    .collect();
    // a nested root shadows the one containing it, so the deepest match wins
    roots.sort_by_key(|root| std::cmp::Reverse(root.components().count()));
    roots
}

#[cfg(test)]
mod tests {
    use super::{BY_SOURCES, DiscoveredProject, build_project_db, is_hidden_within};
    use ruff_db::files::File;
    use salsa::Setter as _;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::path::Path;
    use ty_project::{Db, ProjectDatabase};

    /// whether salsa refuses `write` because the input it writes is frozen
    ///
    /// each write gets a db of its own, built outside the panic it is expected to raise, so a
    /// build that panics on its own fails the test rather than passing it
    fn refuses_as_frozen(write: impl FnOnce(&mut ProjectDatabase, File)) -> bool {
        let project = tempfile::tempdir().expect("tempdir");
        std::fs::write(project.path().join("main.by"), "x = 1\n").expect("a source");
        let project = DiscoveredProject::discover(project.path()).expect("a project");
        let (db, sources, _, _) =
            build_project_db(&project, BY_SOURCES, None).expect("a project db");
        assert_eq!(sources.len(), 1);
        let file = sources[0].1;
        let mut db = db.0;
        let Err(panic) = catch_unwind(AssertUnwindSafe(|| write(&mut db, file))) else {
            return false;
        };
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or_default();
        message.contains("never-changing inputs cannot be mutated")
    }

    /// the sources are frozen as `by check` freezes them, which only holds for a file indexed
    /// after the freeze: one indexed before it stays mutable, and checking it costs what an
    /// incremental db does
    #[test]
    fn the_sources_a_build_reads_never_change() {
        assert!(refuses_as_frozen(|db, file| {
            file.set_source_text_override(db).to(None);
        }));
    }

    #[test]
    fn the_project_a_build_reads_never_changes() {
        assert!(refuses_as_frozen(|db, _| {
            db.project().set_included_paths(db, Vec::new());
        }));
    }

    #[test]
    fn a_build_never_has_open_files() {
        assert!(refuses_as_frozen(|db, _| {
            db.project()
                .set_open_files(db, std::iter::empty().collect());
        }));
    }

    #[test]
    fn a_hidden_directory_is_not_project_source() {
        let root = Path::new("/p");
        assert!(is_hidden_within(
            Path::new("/p/.claude/worktrees/x/junk.by"),
            root
        ));
        assert!(is_hidden_within(Path::new("/p/out/main.by"), root));
        assert!(!is_hidden_within(Path::new("/p/src/pkg/main.by"), root));
        // the file's own name is not a directory component
        assert!(!is_hidden_within(Path::new("/p/.hidden.by"), root));
        // a name ty excludes by default is left to the project filter, so that a
        // negated `src.exclude` pattern re-including it isn't quietly undone here
        assert!(!is_hidden_within(Path::new("/p/venv/__init__.by"), root));
        assert!(!is_hidden_within(Path::new("/p/dist/main.by"), root));
    }
}
