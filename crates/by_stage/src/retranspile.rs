//! transpiling again the `.by` modules of a program `by run` runs that were saved after the run
//! transpiled them, or added since
//!
//! a program run in place imports each `.by` module from its transpile in the run cache, and a
//! `.by` saved while the program runs is no longer what that transpile was made from. the program
//! — the process `by run` started, or any python that one started in turn — finds that out as it
//! imports the module, and has `by retranspile` transpile it again as the run transpiled the rest:
//! with the run's configuration, in the run's environment whatever environment asks, out of the
//! project as it is now, through the gate `by run` uses, which checks the whole program. a `.by`
//! added since the run started is transpiled the same way, as the program first imports it. the
//! transpile goes into the run directory (see
//! `run_cache::RunDirectory::store_retranspiled`), and what the program needs to import
//! it, where it is and its `.by` lines, is answered as the map's tables spell an entry. the answer
//! is written beside the transpile too (see
//! `run_cache::RunDirectory::store_retranspiled_answer`), for whatever else reads the run
//! directory to learn of a transpile the program asked for itself
//!
//! what the run was transpiled with is in the run directory's [`RUN_RECORD_FILENAME`]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Context;
use by_transforms::config::Config;
use ruff_db::Db as _;
use ruff_db::system::{OsSystem, System, SystemPath, SystemPathBuf};
use ty_project::{Db as _, ProjectDatabase};
use ty_python_semantic::{UserPackages, type_functions_unanswered};
use ty_static::EnvVars;

use crate::emit::check_running;
use crate::lookups;
use crate::packages::{directory_packages, is_directory_package};
use crate::project::{
    CheckedAgainst, PinnedVariables, build_recorded_run_project_db, resolved_directory,
};
use crate::record::{BuildRecord, build_identity};
use crate::restage::{render_diagnostics, transpile_for_running};
use crate::run_cache::RunDirectory;
use crate::runtime::RuntimeLayout;
use crate::sourcemap::{pack_columns, pack_line_map};
use crate::staging::{RunStart, lay_out_modules};
use crate::stamps::{CLOCK_STAMPS, fill_discovered};

/// the file of a run directory recording what its modules were transpiled with
pub const RUN_RECORD_FILENAME: &str = "_by_run.json";

/// what the modules of a run directory were transpiled with, which a module transpiled again into
/// it is transpiled with too
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunRecord {
    /// as a build tree records it: which build of `by`, the project and its module roots, where
    /// the runtime's helpers are, and the configuration
    build: BuildRecord,
    /// the python environment the project was checked against, whether the run was told it or
    /// found it: a module transpiled again is checked against it, not against the one whatever
    /// asks finds
    environment: Option<RecordedEnvironment>,
    /// the packages of its user the program's python searches, as it was asked before the program
    /// started, where the project was checked with them: a module transpiled again is checked with
    /// them, and without any where there were none then, as the program's `sys.path` has none that
    /// were made since
    user_packages: Option<RecordedUserPackages>,
    /// the directories of the `PYTHONPATH` the project was checked with, absolute, or `None` when
    /// it was checked with none: a module transpiled again is checked with them, not with the
    /// `PYTHONPATH` of whatever asks
    python_path: Option<Vec<PathBuf>>,
    /// every other environment variable reading the project asked for as the run started, with
    /// what it was, `None` for unset: the user's configuration directory, `TY_UV`, a variable a
    /// configuration value names. a module transpiled again is checked with them as they were,
    /// whatever the program has set since
    environment_variables: BTreeMap<String, Option<String>>,
    /// the user's configuration directory the run read a configuration from, `None` where it read
    /// none: a module transpiled again is checked with the configuration of that directory, and
    /// with none where the run had none, whatever the environment now says
    user_config_directory: Option<PathBuf>,
    /// the source roots the run's search paths took, absolute: a module transpiled again is
    /// checked with them, as a program it imports from them runs with them on its `PYTHONPATH`
    source_roots: Vec<PathBuf>,
    /// how the program was started, which says the directory it has at the head of `sys.path`, the
    /// project root for a module and a script's own directory for a script: a module transpiled
    /// again is refused where python, searching it first, would import another module than the
    /// checker reads
    start: RunStart,
}

/// a python environment, as a run recorded it
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecordedEnvironment {
    /// what selected it, which is the interpreter where one did: see
    /// [`PythonEnvironment::selected_by`](ty_python_semantic::PythonEnvironment::selected_by)
    selected_by: PathBuf,
    /// its `sys.prefix`, which is still there once an interpreter that selected it is not, as after
    /// the environment got another python while the program runs
    prefix: PathBuf,
}

impl RecordedEnvironment {
    /// the path that selects the environment now, as `environment.python` takes one
    fn select(&self) -> &Path {
        if self.selected_by.exists() {
            &self.selected_by
        } else {
            &self.prefix
        }
    }
}

/// a [`UserPackages`], as a run recorded it
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecordedUserPackages {
    directory: PathBuf,
    after: Vec<PathBuf>,
}

impl RecordedUserPackages {
    fn new(packages: &UserPackages) -> Self {
        Self {
            directory: packages.directory.as_std_path().to_path_buf(),
            after: packages
                .after
                .iter()
                .map(|directory| directory.as_std_path().to_path_buf())
                .collect(),
        }
    }

    fn read(&self) -> anyhow::Result<UserPackages> {
        Ok(UserPackages {
            directory: system_path(&self.directory)?,
            after: self
                .after
                .iter()
                .map(|directory| system_path(directory))
                .collect::<anyhow::Result<_>>()?,
        })
    }
}

/// `path` as the checker takes one
fn system_path(path: &Path) -> anyhow::Result<SystemPathBuf> {
    SystemPath::from_std_path(path)
        .map(SystemPath::to_path_buf)
        .with_context(|| format!("non-utf8 path: {}", path.display()))
}

impl RunRecord {
    /// the record of a run of the project rooted at `root`, with the module roots `roots`, its
    /// runtime laid out as `runtime`, transpiled with `config`, and checked in `checked`, the db
    /// whose environment and `PYTHONPATH` it records, of a program `start` starts
    pub fn new(
        root: &Path,
        roots: &[PathBuf],
        runtime: &RuntimeLayout,
        config: &Config,
        checked: &ProjectDatabase,
        start: &RunStart,
    ) -> anyhow::Result<Self> {
        let environment = checked
            .project()
            .program_settings(checked)
            .python_environment
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .map(|environment| RecordedEnvironment {
                selected_by: environment.selected_by().as_std_path().to_path_buf(),
                prefix: environment.sys_prefix().as_std_path().to_path_buf(),
            });
        // read as the checker reads it, which leaves out a `PYTHONPATH` that is not utf-8 and
        // each entry that is not, and takes a relative one from its working directory
        let system = checked.system();
        let python_path = system.env_var(EnvVars::PYTHONPATH).ok().map(|python_path| {
            std::env::split_paths(&python_path)
                .filter_map(|path| SystemPathBuf::from_path_buf(path).ok())
                .map(|path| {
                    SystemPath::absolute(path, system.current_directory()).into_std_path_buf()
                })
                .collect()
        });
        let os = system.as_any().downcast_ref::<OsSystem>();
        let read = os.map(OsSystem::env_vars_read).unwrap_or_default();
        // the directory counts only where a configuration was read from it: with none, where the
        // environment would have found one makes no difference to the run
        let user_config_directory = os
            .and_then(OsSystem::user_config_directory_found)
            .flatten()
            .filter(|_| {
                ty_project::metadata::user_configuration_candidates(system)
                    .iter()
                    .any(|candidate| system.is_file(candidate))
            })
            .map(SystemPathBuf::into_std_path_buf);
        Ok(Self {
            build: BuildRecord::new(root, roots, false, runtime, config)?,
            environment,
            user_packages: checked
                .project()
                .metadata(checked)
                .user_packages()
                .map(RecordedUserPackages::new),
            python_path,
            environment_variables: read
                .into_iter()
                .filter(|(name, _)| name != EnvVars::PYTHONPATH)
                .collect(),
            user_config_directory,
            // the roots the run's search paths took rather than those it was named: a root that
            // was no directory as the run started is on no path of the program's, and one made
            // since would otherwise resolve an import of a module transpiled again that the
            // program cannot make
            source_roots: checked
                .project()
                .program(checked)
                .search_paths(checked)
                .source_roots()
                .iter()
                .map(|root| root.as_std_path().to_path_buf())
                .collect(),
            start: start.clone(),
        })
    }

    /// the environment variables a module transpiled again is checked with as the run was, see
    /// [`PinnedVariables`]
    fn pinned(&self) -> anyhow::Result<PinnedVariables> {
        let python_path = self
            .python_path
            .as_ref()
            .map(|python_path| {
                std::env::join_paths(python_path)
                    .ok()
                    .and_then(|joined| joined.into_string().ok())
                    .context("the run's `PYTHONPATH` cannot be written as one again")
            })
            .transpose()?;
        let mut pinned = self.environment_variables.clone();
        pinned.insert(EnvVars::PYTHONPATH.to_owned(), python_path);
        Ok(pinned)
    }

    /// the text of [`RUN_RECORD_FILENAME`]
    pub fn render(&self) -> anyhow::Result<String> {
        let mut rendered =
            serde_json::to_string_pretty(self).context("could not render the run's record")?;
        rendered.push('\n');
        Ok(rendered)
    }

    /// the record of the run directory `run` as the build of `by` named `identity` reads it, or
    /// `None` when it has none, and is no run directory
    ///
    /// which build wrote it is read first, from whatever else the record holds: a build reads all
    /// of a record only when it is the one that wrote it, and one another build wrote is refused
    /// for that, however the two spell a record
    fn read(run: &Path, identity: &str) -> anyhow::Result<Option<Recorded>> {
        let path = run.join(RUN_RECORD_FILENAME);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("could not read {}", path.display()));
            }
        };
        let written_by = match serde_json::from_str::<WrittenBy>(&text) {
            Ok(written_by) => Some(written_by.build.by_build),
            Err(error) if error.classify() == serde_json::error::Category::Data => None,
            Err(error) => {
                return Err(error).with_context(|| format!("could not read {}", path.display()));
            }
        };
        if written_by.as_deref() != Some(identity) {
            return Ok(Some(Recorded::ByAnotherBuild(written_by)));
        }
        serde_json::from_str(&text)
            .map(|record| Some(Recorded::ByThisBuild(Box::new(record))))
            .with_context(|| format!("could not read {}", path.display()))
    }
}

/// what a run record says of the build of `by` that wrote it, and nothing else
#[derive(serde::Deserialize)]
struct WrittenBy {
    build: WrittenByBuild,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WrittenByBuild {
    by_build: String,
}

/// a run directory's record, as a build of `by` reads it
enum Recorded {
    /// written by the build reading it
    ByThisBuild(Box<RunRecord>),
    /// written by another build, which it names, or `None` for one whose record does not name a
    /// build where this build's does
    ByAnotherBuild(Option<String>),
}

/// one `.by` module transpiled again, as the map's tables spell its entry
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Retranspiled {
    /// the file asked about, as it was named
    source: PathBuf,
    /// where the transpile is, which is the entry's key in each of the map's tables
    key: PathBuf,
    /// the `.by`, as the map names it
    by_path: PathBuf,
    /// the line table, packed as `SOURCEMAP` packs it
    lines: String,
    /// the columns, packed as `COLUMNS` packs them
    columns: String,
    /// the entry of `DIGESTS`: the digests of the `.by` that was read and the python written
    digests: Digests,
    /// the directories above the module that the checker reads as packages without an
    /// initializer, which the program imports as packages: a module added since the run started
    /// can be in one the run did not know of
    packages: Vec<PathBuf>,
}

/// a directory asked about, and whether the checker reads it as a package without an initializer,
/// which the program imports as a package rather than as python's namespace package: one made
/// since the run started, which holds a module added since, is one the run did not know of
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Directory {
    /// the directory asked about, as it was named
    source: PathBuf,
    package: bool,
    /// the directory of the tree a build would lay it out as, `None` where it lays none of it out
    tree: Option<String>,
}

/// a file asked about that is no basedpython source, and whether a build would lay it out as a
/// module of the program, which a program run in place imports only then: a `.py` added since the
/// run started is one where the build would lay it out
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Placement {
    /// the file asked about, as it was named
    source: PathBuf,
    laid_out: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Digests {
    by: String,
    py: String,
}

/// why one `.by` module was not transpiled again
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Refusal {
    /// the file asked about, as it was named
    source: PathBuf,
    /// one sentence, written for a user
    refused: String,
    /// the errors behind it, one line each, when it does not check
    diagnostics: Vec<String>,
}

/// a `.by` module whose source does not parse, which raises its `SyntaxError` as python raises
/// one for a `.py` that does not parse, as it is imported
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct UnparsedModule {
    /// the file asked about, as it was named
    source: PathBuf,
    unparsed: crate::emit::Uncompilable,
    /// the parser's error, one line, as a refusal carries the checker's, see
    /// [`Retranspile::refusing_unparsed`]
    #[serde(skip)]
    diagnostics: Vec<String>,
}

/// what became of one module of a [`retranspile`]
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum Retranspile {
    Transpiled(Retranspiled),
    Directory(Directory),
    Placement(Placement),
    Unparsed(UnparsedModule),
    Refused(Refusal),
}

impl Retranspile {
    /// `source`, as it was named, refused for `refused`, one sentence written for a user: for a
    /// caller that refuses a file before it asks [`retranspile`] about it
    pub fn refused(source: PathBuf, refused: String) -> Self {
        Self::Refused(Refusal {
            source,
            refused,
            diagnostics: Vec::new(),
        })
    }

    pub fn is_refused(&self) -> bool {
        matches!(self, Self::Refused(_))
    }

    /// the answer, with a module whose source does not parse refused, for its parser's error: what
    /// a client that swaps a module into a running program reads, which cannot swap in one python
    /// would raise a `SyntaxError` for importing. the runner, which raises that `SyntaxError`,
    /// reads [`Retranspile::Unparsed`] itself. a file that is no basedpython source is refused
    /// as one too, which no such client swaps in: only the runner asks where one is laid out
    #[must_use]
    pub fn refusing_unparsed(self) -> Self {
        match self {
            Self::Unparsed(unparsed) => Self::Refused(Refusal {
                refused: format!("`{}` does not parse", unparsed.source.display()),
                source: unparsed.source,
                diagnostics: unparsed.diagnostics,
            }),
            Self::Placement(placement) => Self::Refused(Refusal {
                refused: format!(
                    "`{}` is not one of the project's `.by` sources",
                    placement.source.display()
                ),
                source: placement.source,
                diagnostics: Vec::new(),
            }),
            other => other,
        }
    }

    /// the answer as `by retranspile` prints it, a line of json, and as the run directory records
    /// it beside the transpile, see `RunDirectory::store_retranspiled_answer`
    pub fn render(&self) -> anyhow::Result<String> {
        let mut line =
            serde_json::to_string(self).context("could not render a module transpiled again")?;
        line.push('\n');
        Ok(line)
    }
}

/// what `retranspile` found the program as it was to come to: what the check read, what it
/// reported, and each module it transpiled, kept in the run directory for whatever asks while all
/// of that is as it was
///
/// the check and the transpiles read nothing but the files they looked up, the stamps, the record of
/// the run and this build of `by`, which the run directory is made by. so while every path the db
/// looked up holds what it held, and the project's sources and stamps are the ones they were,
/// checking the program again would find what this one found, and transpiling a module again would
/// write what it wrote
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Check {
    /// the project's `.by` sources the program was checked as
    sources: Vec<PathBuf>,
    /// the stamps the modules were transpiled with but those read off the clock, which the
    /// project as it was gave: its commit, among them
    stamps: BTreeMap<String, String>,
    /// every path the db looked up, with what it found there, as [`lookups::found_by`] spells it
    inputs: Vec<(PathBuf, String)>,
    /// the errors that kept the program from running, one line each, none when it checked
    blocking: Vec<String>,
    /// each module transpiled, by its `.by` as the map names it
    answers: BTreeMap<PathBuf, Retranspiled>,
}

impl Check {
    /// whether every path the check looked up still holds what it held
    fn holds(&self, system: &dyn System) -> bool {
        lookups::all_hold(&self.inputs, system)
    }
}

/// one file a [`retranspile`] was asked about: answered for what it is, a directory or a file that
/// is none of the project's sources, or the source to transpile it from
enum Asked<'a> {
    Answered(Retranspile),
    Source(&'a PathBuf, &'a (PathBuf, ruff_db::files::File)),
}

/// transpile `files`, `.by` modules of the program running out of the run directory `run`, again,
/// into `run`, as the run transpiled them: a module saved since the run transpiled it, or added
/// since. each is refused on its own when it is not one of the project's sources, and every one is
/// when the program as it is now does not check or holds two files that are one module, as `by run`
/// refuses it, `run` is not the directory of a program run in
/// place, or this is not the build of `by` that transpiled the run, whose transpile it could not
/// promise to reproduce. a directory among `files` is answered with whether the program imports it
/// as a package
///
/// the run records the stamps it was given, and those `by` works out for itself out of the
/// project are worked out again: a module transpiled again is transpiled out of the project as it
/// is now
pub fn retranspile(run: &Path, files: &[PathBuf]) -> anyhow::Result<Vec<Retranspile>> {
    let refuse = |source: &Path, refused: String, diagnostics: Vec<String>| {
        Retranspile::Refused(Refusal {
            source: source.to_path_buf(),
            refused,
            diagnostics,
        })
    };
    // refused before anything else is read: whatever is not a run directory of the run cache
    // has nowhere to put a transpile
    let run = match RunDirectory::open(run) {
        Ok(run) => run,
        Err(error) => {
            return Ok(files
                .iter()
                .map(|file| refuse(file, format!("{error:#}"), Vec::new()))
                .collect());
        }
    };
    let identity = match build_identity() {
        Ok(identity) => identity,
        Err(reason) => {
            return Ok(files
                .iter()
                .map(|file| refuse(file, reason.to_owned(), Vec::new()))
                .collect());
        }
    };
    let read = match RunRecord::read(run.dir(), identity)? {
        Some(Recorded::ByThisBuild(record)) => Ok(*record),
        Some(Recorded::ByAnotherBuild(Some(by_build))) => Err(format!(
            "the program's modules were transpiled by by {by_build}, and this is by {identity}, \
             which may transpile them otherwise"
        )),
        Some(Recorded::ByAnotherBuild(None)) => Err(format!(
            "the program's modules were transpiled by another build of by, whose \
             `{RUN_RECORD_FILENAME}` names no build where this one's does, and this is by \
             {identity}, which may transpile them otherwise"
        )),
        None => Err(format!(
            "`{}` is not the directory of a program `by run` runs: it holds no \
             `{RUN_RECORD_FILENAME}`",
            run.dir().display()
        )),
    };
    let record = match read {
        Ok(record) => record,
        Err(refused) => {
            return Ok(files
                .iter()
                .map(|file| refuse(file, refused.clone(), Vec::new()))
                .collect());
        }
    };
    let mut config = record.build.config()?;
    let target = config.min_version.to_string();
    fill_discovered(
        &mut config.stamps,
        &record.build.project_root,
        Some(&target),
    );
    let checked_against = record
        .environment
        .as_ref()
        .map(|environment| {
            Ok::<_, anyhow::Error>(CheckedAgainst {
                environment: system_path(environment.select())?,
                user_packages: record
                    .user_packages
                    .as_ref()
                    .map(RecordedUserPackages::read)
                    .transpose()?,
            })
        })
        .transpose()?;
    let user_config_directory = record
        .user_config_directory
        .as_deref()
        .and_then(SystemPath::from_std_path)
        .map(SystemPath::to_path_buf);
    // what discovering the project reads around the db, spelled before discovery reads it, so that
    // a file changed while the check runs is found changed afterwards rather than taken for what
    // the check read: the user's configuration, and the project's, from the project's directory
    // up, where a configuration file made above it can make it another project. what uv reads
    // beside them is kept only where uv turns out to manage the project
    let discovered_from = dunce::canonicalize(&record.build.project_root)
        .unwrap_or_else(|_| record.build.project_root.clone());
    let discovered_from = system_path(&discovered_from)?;
    let around = OsSystem::new(&discovered_from)
        .pinning_user_config_directory(user_config_directory.clone());
    let configuration: Option<Vec<(PathBuf, String)>> =
        ty_project::metadata::user_configuration_candidates(&around)
            .into_iter()
            .map(|candidate| SystemPath::absolute(candidate, &discovered_from))
            .chain(ty_project::metadata::project_configuration_candidates(
                &discovered_from,
                true,
            ))
            .map(SystemPathBuf::into_std_path_buf)
            // a directory that is not there is on no search path, and so is never looked up
            .chain(
                record
                    .user_packages
                    .iter()
                    .map(|packages| packages.directory.clone()),
            )
            .map(|path| {
                let found = lookups::found_in(&around, &path)?;
                Some((path, found))
            })
            .collect();
    let unanswered = type_functions_unanswered();
    let (db, sources, rebuilder, _) = build_recorded_run_project_db(
        &record.build.project_root,
        checked_against.as_ref(),
        record.pinned()?,
        user_config_directory,
        &record
            .source_roots
            .iter()
            .map(|root| system_path(root))
            .collect::<anyhow::Result<Vec<_>>>()?,
    )?;
    let placement = record.build.placement(&db);
    let copies: Vec<String> = record
        .build
        .runtime_layout(&placement)
        .files()
        .filter_map(|copy| std::fs::read_to_string(run.dir().join(copy)).ok())
        .collect();
    // what a build would lay out, which a module of the program is only where it does: a project
    // `by run` would refuse, holding two files that are one module, a `.by` added beside a `.py`
    // among them, transpiles no module, as either of the two would shadow the other
    let layout = lay_out_modules(
        &db,
        &record.build.project_root,
        &record.build.module_roots,
        &record.start,
    );
    // a directory of the mirror is the project directory at the same path: one the build lays
    // nothing out below is none
    let tree_of = |directory: &Path| -> Option<String> {
        let wanted = dunce::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf());
        let layout = layout.as_ref().ok()?;
        if !layout.directories.contains(&wanted) {
            return None;
        }
        let below = wanted.strip_prefix(&record.build.project_root).ok()?;
        let names: Option<Vec<&str>> = below
            .components()
            .map(|component| component.as_os_str().to_str())
            .collect();
        Some(names?.join("/"))
    };
    let mut asked: Vec<Asked<'_>> = Vec::with_capacity(files.len());
    for file in files {
        if file.is_dir() {
            asked.push(Asked::Answered(Retranspile::Directory(Directory {
                source: file.clone(),
                package: is_directory_package(&db, &resolved_directory(file)),
                tree: tree_of(file),
            })));
            continue;
        }
        if file.extension().and_then(std::ffi::OsStr::to_str) != Some("by") {
            let wanted = dunce::canonicalize(file).unwrap_or_else(|_| file.clone());
            asked.push(Asked::Answered(Retranspile::Placement(Placement {
                source: file.clone(),
                laid_out: layout
                    .as_ref()
                    .is_ok_and(|layout| layout.modules.contains(&wanted)),
            })));
            continue;
        }
        let wanted = resolved_directory(file);
        asked.push(
            match sources
                .iter()
                .find(|(path, _)| *path == wanted || resolved_directory(path) == wanted)
            {
                Some(source) => Asked::Source(file, source),
                None => Asked::Answered(refuse(
                    file,
                    format!(
                        "`{}` is not one of the project's `.by` sources",
                        file.display()
                    ),
                    Vec::new(),
                )),
            },
        );
    }
    if let Err(error) = &layout {
        return Ok(asked
            .into_iter()
            .map(|asked| match asked {
                Asked::Answered(answer) => answer,
                Asked::Source(file, _) => refuse(file, format!("{error:#}"), Vec::new()),
            })
            .collect());
    }
    let source_paths: Vec<PathBuf> = sources.iter().map(|(path, _)| path.clone()).collect();
    let stamps: BTreeMap<String, String> = config
        .stamps
        .iter()
        .filter(|(name, _)| !CLOCK_STAMPS.contains(&name.as_str()))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    // what an earlier check found, while the program is as it was then: every process of the
    // program asks of each module saved, and the answer does not change while nothing it read does
    let earlier = run
        .check()
        .and_then(|text| serde_json::from_str::<Check>(&text).ok())
        .filter(|check| {
            check.sources == source_paths && check.stamps == stamps && check.holds(db.system())
        });
    let wanted_any = asked.iter().any(|asked| matches!(asked, Asked::Source(..)));
    let fresh = earlier.is_none();
    let mut check = match earlier {
        Some(check) => check,
        // the program as `by run` would check it now, every module as it is: a module that
        // checks on its own can still break one that imports it, which the program would run
        None if wanted_any => Check {
            sources: source_paths,
            stamps,
            inputs: Vec::new(),
            blocking: render_diagnostics(&*db, &check_running(&db, &sources)),
            answers: BTreeMap::new(),
        },
        None => {
            return Ok(asked
                .into_iter()
                .filter_map(|asked| match asked {
                    Asked::Answered(answer) => Some(answer),
                    Asked::Source(..) => None,
                })
                .collect());
        }
    };
    let blocking = check.blocking.clone();
    let mut added = false;
    let mut outcomes = Vec::with_capacity(files.len());
    for asked in asked {
        let (file, source) = match asked {
            Asked::Source(file, source) => (file, source),
            Asked::Answered(answer) => {
                outcomes.push(answer);
                continue;
            }
        };
        // what does not parse is a `SyntaxError` as it is imported, as python raises one, whatever
        // else the program checks with
        if let Some(unparsed) = crate::emit::unparsed(&db, source.1) {
            let diagnostics = by_transforms::source_syntax_error(&*db, source.1)
                .map(|error| crate::emit::transpile_failure_diagnostic(source.1, &error))
                .into_iter()
                .collect::<Vec<_>>();
            outcomes.push(Retranspile::Unparsed(UnparsedModule {
                source: file.clone(),
                unparsed,
                diagnostics: render_diagnostics(&*db, &diagnostics),
            }));
            continue;
        }
        if !blocking.is_empty() {
            outcomes.push(refuse(
                file,
                format!(
                    "the program does not check with `{}` as it is now",
                    file.display()
                ),
                blocking.clone(),
            ));
            continue;
        }
        let by_path = resolved_directory(&source.0);
        if let Some(answer) = check.answers.get(&by_path) {
            outcomes.push(Retranspile::Transpiled(Retranspiled {
                source: file.clone(),
                ..answer.clone()
            }));
            continue;
        }
        match transpile_for_running(
            &db,
            source,
            &record.build,
            &placement,
            &config,
            &rebuilder,
            &copies,
        )? {
            Ok((entry, python)) => {
                let entry = run.store_retranspiled(entry, &python)?;
                let transpile = entry.py_path.clone();
                let answer = Retranspile::Transpiled(Retranspiled {
                    source: file.clone(),
                    lines: pack_line_map(&entry.line_map),
                    columns: pack_columns(&entry.columns),
                    digests: Digests {
                        by: entry.by_digest,
                        py: entry.py_digest,
                    },
                    packages: directory_packages(
                        &db,
                        &record.build.module_roots,
                        std::iter::once(source.0.as_path()),
                    )
                    .into_iter()
                    .collect(),
                    key: entry.py_path,
                    by_path: entry.by_path,
                });
                run.store_retranspiled_answer(&transpile, &answer.render()?)?;
                if let Retranspile::Transpiled(transpiled) = &answer {
                    check.answers.insert(by_path, transpiled.clone());
                    added = true;
                }
                outcomes.push(answer);
            }
            Err(diagnostics) => outcomes.push(refuse(
                file,
                format!("`{}` does not check", file.display()),
                render_diagnostics(&*db, &diagnostics),
            )),
        }
    }
    // a python that said nothing of a type function may answer for it the next time, whether the
    // check ran it or the transpile of a module that an earlier check has no answer for
    if type_functions_unanswered() != unanswered {
        return Ok(outcomes);
    }
    if fresh {
        // everything the check and the transpiles looked up, which the db holds by now
        let inputs = lookups::looked_up(&*db);
        // a check that read a file as something it does not hold is no answer for later
        let Some(mut inputs) = inputs else {
            return Ok(outcomes);
        };
        let Some(configuration) = &configuration else {
            return Ok(outcomes);
        };
        let uv_unused: Vec<PathBuf> = if db.project().metadata(&*db).project_uses_uv() {
            Vec::new()
        } else {
            let read: Vec<SystemPathBuf> =
                ty_project::metadata::project_configuration_candidates(&discovered_from, false);
            ty_project::metadata::project_configuration_candidates(&discovered_from, true)
                .into_iter()
                .filter(|candidate| !read.contains(candidate))
                .map(SystemPathBuf::into_std_path_buf)
                .collect()
        };
        inputs.extend(
            configuration
                .iter()
                .filter(|(path, _)| !uv_unused.contains(path))
                .cloned(),
        );
        check.inputs = inputs;
    }
    if fresh || added {
        run.store_check(&serde_json::to_string(&check).context("could not render a check")?)?;
    }
    Ok(outcomes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a directory holding a run's record that is not a run directory of the run cache is refused
    /// for every file before the record is read, or anything checked
    #[test]
    fn a_record_outside_the_run_cache_is_refused_before_it_is_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(RUN_RECORD_FILENAME), "not a record").unwrap();
        let file = dir.path().join("main.by");

        let outcomes = retranspile(dir.path(), std::slice::from_ref(&file)).unwrap();

        let refused: Vec<String> = outcomes
            .iter()
            .map(|outcome| match outcome {
                Retranspile::Refused(refusal) => refusal.refused.clone(),
                Retranspile::Transpiled(transpiled) => {
                    format!("transpiled {}", transpiled.key.display())
                }
                Retranspile::Directory(directory) => {
                    format!("directory {}", directory.source.display())
                }
                Retranspile::Placement(placement) => {
                    format!("placement {}", placement.source.display())
                }
                Retranspile::Unparsed(unparsed) => {
                    format!("unparsed {}", unparsed.source.display())
                }
            })
            .collect();
        assert_eq!(
            refused,
            [format!(
                "`{}` is not a run directory of the run cache",
                dir.path().display()
            )]
        );
    }
}
