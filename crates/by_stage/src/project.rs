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
use ruff_db::Db as _;
use ruff_db::files::File;
use ruff_db::system::{OsSystem, System, SystemPath, SystemPathBuf};
use ruff_python_ast::PythonVersion;
use ruff_ranged_value::RangedValue;
use ty_module_resolver::UNBUILT_DIRECTORIES;
use ty_project::metadata::options::{EnvironmentOptions, Options, Rules};
use ty_project::metadata::python_version::SupportedPythonVersion;
use ty_project::metadata::value::RelativePathBuf;
use ty_project::{Db, ProjectDatabase, ProjectMetadata, UvWorkspace};
use ty_python_semantic::Db as _;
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
    /// its own name the only one the rule could report there
    #[must_use]
    pub fn with_session_root(&self, extra: &SystemPath) -> Self {
        let db = self.rebuild_database();
        let mut roots: Vec<RelativePathBuf> = db
            .project()
            .program(&db)
            .search_paths(&db)
            .first_party_roots()
            .map(RelativePathBuf::cli)
            .collect();
        roots.push(RelativePathBuf::cli(extra));
        let mut metadata = self.metadata.clone();
        metadata.apply_override_options(Options {
            environment: Some(EnvironmentOptions {
                root: Some(roots),
                ..EnvironmentOptions::default()
            }),
            rules: Some(Rules::from_iter([(
                RangedValue::cli("shadowed-first-party-module".to_owned()),
                RangedValue::cli(Level::Ignore),
            )])),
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
/// configuration, and, where uv's discovery is on (`TY_UV`), the uv workspace the project at
/// `path` is a member of, whose root is then the project's unless the project configures ty
/// itself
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
/// workspace the project at `path` is a member of, where uv's discovery is on
///
/// apart for the language server, which reads the user-level configuration into a project it
/// could not discover, to fall back on, but asks uv about none
pub fn read_uv_workspace(
    metadata: &mut ProjectMetadata,
    path: &SystemPath,
    system: &dyn System,
) -> anyhow::Result<()> {
    if metadata.use_uv().workspace_discovery_enabled() {
        let workspace = UvWorkspace::discover(path, system);
        metadata.apply_uv_workspace(system, workspace)?;
    }
    Ok(())
}

/// the project at `path`, read as `by check` reads it: its own configuration, and what
/// [`read_surrounding_configuration`] reads around it
pub fn discover_project(path: &SystemPath, system: &dyn System) -> anyhow::Result<ProjectMetadata> {
    let mut metadata = ProjectMetadata::discover(path, system)
        .with_context(|| format!("failed to discover project at {path}"))?;
    read_surrounding_configuration(&mut metadata, path, system)?;
    Ok(metadata)
}

/// a project discovered once, for every database a command builds of it and every option it
/// reads from it
///
/// discovering the project is reading its configuration, the user-level one among it, and where
/// uv's discovery is on (`TY_UV`), asking uv about its workspace. a command that discovered it
/// again for each answer it took from it paid for that each time, and two discoveries need not
/// agree: the configuration or the workspace can change in between
#[derive(Clone)]
pub struct DiscoveredProject {
    metadata: ProjectMetadata,
    /// the directory it was discovered from, canonical, which the system its databases read
    /// through starts in
    cwd: SystemPathBuf,
    /// the environment variables it was read with as a command pinned them, which its databases
    /// read it with too, see [`PinnedVariables`]
    pinned: PinnedVariables,
}

impl DiscoveredProject {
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
        Self::discover_pinned(start, PinnedVariables::new())
    }

    /// [`Self::discover`], reading the project with the environment variables `pinned` as a
    /// command pinned them, whatever this process's environment holds
    pub fn discover_pinned(start: &Path, pinned: PinnedVariables) -> anyhow::Result<Self> {
        let canonical = dunce::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
        let cwd = SystemPath::from_std_path(&canonical)
            .with_context(|| format!("non-utf8 path: {}", canonical.display()))?
            .to_path_buf();
        let metadata = discover_project(&cwd, &OsSystem::with_env_vars(&cwd, pinned.clone()))?;
        Ok(Self {
            metadata,
            cwd,
            pinned,
        })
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
/// output directory rather than beside the source, so a `.py` is an input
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

/// [`build_project_db`], checking the project against the python environment `python` — an
/// interpreter or the environment holding it, as `by check --python` takes — rather than the
/// one the project's configuration and discovery would find, and analysing it at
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
    python: Option<&SystemPath>,
    python_version: Option<PythonVersion>,
    only: Option<&[PathBuf]>,
) -> anyhow::Result<ProjectBuild> {
    let system = OsSystem::with_env_vars(&project.cwd, project.pinned.clone());
    let mut project_metadata = project.metadata.clone();
    let python_version = python_version
        .map(|version| {
            SupportedPythonVersion::try_from(version).map_err(|version| {
                anyhow::anyhow!("ty cannot analyse a project at python {version}")
            })
        })
        .transpose()?;
    if python.is_some() || python_version.is_some() {
        project_metadata.set_override_options(Options {
            environment: Some(EnvironmentOptions {
                python: python.map(RelativePathBuf::cli),
                python_version: python_version.map(RangedValue::cli),
                ..EnvironmentOptions::default()
            }),
            ..Options::default()
        });
    }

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
    ruff_db::disable_lru(&mut db);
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
        pinned: project.pinned.clone(),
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

/// the `.by` modules the checker has resolved an import of the program to, in a first-party module
/// root, that are none of `sources`, the project's files: one in a directory the project reaches
/// through a link, which the project's files leave out, or one its configuration excludes. the
/// checker reads each as a module of the program without reporting what is wrong in it, and python
/// imports each, so a program runs with them transpiled
///
/// only what `db` has looked up is asked about: the modules of a program checked with it
pub fn imported_modules_beside(
    db: &ProjectDatabase,
    sources: &[(PathBuf, File)],
) -> Vec<(PathBuf, File)> {
    let known: std::collections::HashSet<File> = sources.iter().map(|(_, file)| *file).collect();
    let mut found: Vec<(PathBuf, File)> = db
        .files()
        .system_files()
        .into_iter()
        .filter(|file| !known.contains(file) && is_first_party_module(db, *file))
        .filter_map(|file| {
            Some((
                file.path(db).as_system_path()?.as_std_path().to_path_buf(),
                file,
            ))
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

/// whether `file` is a `.by` the checker resolves the module it names to, in a first-party module
/// root
pub(crate) fn is_first_party_module(db: &ProjectDatabase, file: File) -> bool {
    file.exists(db)
        && file
            .path(db)
            .as_system_path()
            .is_some_and(|path| path.extension() == Some("by"))
        && ty_module_resolver::file_to_module(db, db.program_file(file).resolver_file(db))
            .and_then(|module| module.search_path(db))
            .is_some_and(ty_module_resolver::SearchPath::is_first_party)
}

/// the project `by run` runs, with the `.by` sources it stages, checked against the python
/// environment `python` as `build_project_db_for` takes one
///
/// the language server builds it from the project discovered in the directory it would start
/// `by run` in, to run a
/// program through `by run` exactly when `by run` would run it: with no source to stage, `by run`
/// refuses to run (`no .by files found`)
pub fn build_run_project_db(
    project: &DiscoveredProject,
    python: Option<&SystemPath>,
) -> anyhow::Result<ProjectBuild> {
    build_project_db_for(project, BY_SOURCES, None, python, None, None)
}

/// [`build_run_project_db`] as a run recorded it: the project `by run` started in `cwd` ran,
/// checked against the python environment `python`, with the environment variables `pinned` as
/// the run had them rather than as this process has them
pub(crate) fn build_recorded_run_project_db(
    cwd: &Path,
    python: Option<&SystemPath>,
    pinned: PinnedVariables,
) -> anyhow::Result<ProjectBuild> {
    build_run_project_db(&DiscoveredProject::discover_pinned(cwd, pinned)?, python)
}

/// whether the project `db` holds has a source `by run` would stage, which the language server
/// asks of its own db for a project `by run` cannot discover
pub fn has_run_sources(db: &ProjectDatabase) -> bool {
    let root = db.project().root(db).as_std_path();
    !project_sources(db, BY_SOURCES, root, None).is_empty()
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

/// the directories of the project the checker resolves an import against ahead of the standard
/// library, each kind in the order the checker reads it, as absolute paths
///
/// python puts the standard library and the environment's installed packages on `sys.path`
/// itself, where the checker reads them, so these are all a program run in place puts there. of
/// the [`module_roots`], they leave out the installed packages of a virtual environment kept in the
/// project, which the checker reads after the standard library
#[derive(Debug)]
pub struct SearchRoots {
    /// the extra paths, `environment.extra-paths` and then those of `PYTHONPATH`, which the
    /// checker reads ahead of the first-party roots
    pub extra: Vec<PathBuf>,
    /// the first-party module roots
    pub first_party: Vec<PathBuf>,
}

impl SearchRoots {
    /// every one of them, in the order the checker reads them
    pub fn in_order(&self) -> Vec<PathBuf> {
        self.extra
            .iter()
            .chain(&self.first_party)
            .cloned()
            .collect()
    }
}

/// the [`SearchRoots`] of the project `db` holds, rooted at `cwd`: only those inside it, as for
/// [`module_roots`]
pub fn search_roots(db: &ProjectDatabase, cwd: &Path) -> SearchRoots {
    let search_paths = db.project().program(db).search_paths(db);
    let inside = |paths: &mut dyn Iterator<Item = &SystemPath>| -> Vec<PathBuf> {
        paths
            .map(|path| PathBuf::from(path.as_str()))
            .filter(|path| path.starts_with(cwd))
            .collect()
    };
    SearchRoots {
        extra: inside(&mut search_paths.extra_paths()),
        first_party: inside(&mut search_paths.first_party_roots()),
    }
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
