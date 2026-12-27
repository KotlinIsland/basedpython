#![warn(
    clippy::disallowed_methods,
    reason = "Prefer System trait methods over std methods in ty crates"
)]
use crate::glob::{GlobFilterCheckMode, IncludeResult};
use crate::metadata::options::{
    OptionDiagnostic, ToProgramSettingsError, return_value_marker_diagnostics,
};
use crate::parallel::ParallelIteratorExt;
use crate::script::Script;
use crate::walk::{ProjectFilesFilter, ProjectFilesWalker};
#[cfg(feature = "testing")]
pub use db::testing::TestDb;
pub use db::{
    ChangeResult, CheckMode, Db, ProjectDatabase, SalsaMemoryDump, pyproject_dependency_manifest,
};
use files::{Index, Indexed, IndexedFiles};

use metadata::settings::Settings;
pub use metadata::{ProjectMetadata, ProjectMetadataError};
use rayon::iter::IntoParallelIterator;
use ruff_db::diagnostic::{
    Annotation, Diagnostic, DiagnosticId, Severity, Span, SubDiagnostic, SubDiagnosticSeverity,
};
use ruff_db::files::{File, FilePath, system_path_to_directory, system_path_to_file};
use ruff_db::panic::PanicActivity;
use ruff_db::parsed::parsed_module;
use ruff_db::system::{SystemPath, SystemPathBuf, deduplicate_nested_paths};
use rustc_hash::FxHashSet;
use salsa::{Database, Durability, Setter};
pub use script::script_tag;
use std::backtrace::BacktraceStatus;
use std::collections::{BTreeSet, hash_set};
use std::iter::FusedIterator;
use std::panic::{AssertUnwindSafe, UnwindSafe};
use std::sync::Arc;
use std::time::Duration;
use ty_module_resolver::KnownModule;
use ty_python_core::ProgramFile;
use ty_python_core::program::{FallibleStrategy, Program, ProgramSettings, PythonEnvironmentError};
pub use ty_python_semantic::Db as SemanticDb;
use ty_python_semantic::dependency::{DependencyMetadata, DependencyProjectKind};
use ty_python_semantic::lint::RuleSelection;
use ty_python_semantic::types::ProgramEnvironment;
use uv::DependencyMetadataError;
pub use uv::{
    ScriptEnvironmentAvailability, UseUv, UvEnvironments, UvSyncChanges, UvWorkspace,
    uv_test_env_vars,
};

/// the build backend basedpython packages a project into a wheel with
const BASEDPYTHON_BUILD_BACKEND: &str = "basedpython.build";

pub mod api_lock;
pub mod baseline;
pub mod build_output;
mod db;
mod files;
pub mod git_merge;
pub mod glob;
pub mod linter;
pub mod metadata;
pub mod parallel;
mod prefetch;
mod script;
pub mod uv;
mod walk;
pub mod watch;

/// The project as a Salsa ingredient.
///
/// ## How is a project different from a program?
/// There are two (related) motivations:
///
/// 1. Program is defined in `ty_python_core` and it can't reference the settings types for the linter and formatter
///    without introducing a cyclic dependency. The project is defined in a higher level crate
///    where it can reference these setting types.
/// 2. Running `ruff check` with different target versions results in different programs (settings) but
///    it remains the same project. That's why program is a narrowed view of the project only
///    holding on to the most fundamental settings required for checking.
#[salsa::input(heap_size=ruff_memory_usage::heap_size)]
#[derive(Debug)]
pub struct Project {
    /// The files that are open in the project.
    #[returns(ref)]
    #[default]
    open_fileset: FxHashSet<File>,

    /// The first-party files of this project.
    #[default]
    #[returns(ref)]
    file_set: IndexedFiles,

    /// the files of the project as its configuration makes it, whatever paths the current run
    /// was restricted to (see [`Self::source_files`]). indexed, lazily, only while check paths
    /// narrow `file_set`, since otherwise the two are one set
    #[default]
    #[returns(ref)]
    source_file_set: IndexedFiles,

    /// The metadata describing the project, including the unresolved options.
    ///
    /// We box the metadata here because it's a fairly large type and
    /// reducing the size of `Project` helps reduce the size of the
    /// salsa allocated table for `Project`.
    #[returns(deref)]
    pub metadata: Box<ProjectMetadata>,

    /// The resolved project settings.
    ///
    /// We box the metadata here because it's a fairly large type and
    /// reducing the size of `Project` helps reduce the size of the
    /// salsa allocated table for `Project`.
    #[returns(deref)]
    pub settings: Box<Settings>,

    /// The settings used to construct the Python program for this project.
    #[returns(ref)]
    pub program_settings: ProgramSettings,

    /// How to discover project files, independently of open-file bookkeeping and import resolution.
    /// Unlike `open_fileset`, indexing discovers new files beneath its configured paths.
    #[default]
    #[returns(ref)]
    indexing_mode: ProjectIndexing,

    /// Diagnostics that were generated when resolving the project settings.
    #[returns(deref)]
    settings_diagnostics: Vec<OptionDiagnostic>,

    /// The check mode requested by the caller.
    ///
    /// Project-wide checks cover only open files while indexing is disabled. The project
    /// retains the requested mode so it can use it when indexing resumes.
    #[default]
    #[returns(copy)]
    check_mode: CheckMode,

    #[default]
    #[returns(copy)]
    verbose_flag: bool,

    /// Whether to enforce exclusion rules even to files explicitly passed to ty on the command line.
    #[default]
    #[returns(copy)]
    force_exclude_flag: bool,
}

/// the inputs of a [`Project`] besides its settings that decide which of its files are checked
#[derive(Debug)]
struct CheckInputs {
    indexing: ProjectIndexing,
    check_mode: CheckMode,
    verbose: bool,
    force_exclude: bool,
}

/// A checker for the part of a project the type checker does not read.
///
/// The type checker reads Python. A project can hold files of another language
/// that are still part of it — a Django template is compiled and rendered rather
/// than typed — and what such a file gets wrong is worked out somewhere that has
/// read the whole project rather than the file on its own.
///
/// Registering one of these with [`ProjectDatabase::set_checker`] joins it to
/// [`ProjectDatabase::check`], which stays the single place that knows how to
/// check a project: the extra files go through the same parallel loop, the same
/// [`ProgressReporter`], and the same output formats and exit codes, and an editor
/// registering the same checker reports exactly what the command line does.
///
/// A project the checker has nothing to say about must answer `files` with an
/// empty set: nothing else is called for such a project, so it pays nothing.
pub trait ProjectChecker: Send + Sync + std::panic::RefUnwindSafe {
    /// Whether `path` is this checker's rather than the type checker's.
    ///
    /// A file this answers `true` for is kept out of the project's file set even
    /// when it was named on the command line, which is otherwise taken to mean
    /// "analyze this whatever its extension is". Reading a Django template as
    /// Python produces a page of syntax errors about a file that is not Python.
    fn owns(&self, db: &dyn Db, path: &SystemPath) -> bool;

    /// The project's files this checker answers for.
    ///
    /// None of them is in the project's file set — the type checker must never be
    /// handed one — so this is the only thing that says they exist.
    fn files(&self, db: &dyn Db) -> Vec<File>;

    /// Everything wrong with `file`, which is one of [`Self::files`].
    fn check_file(&self, db: &dyn Db, file: File) -> Vec<Diagnostic>;

    /// What this checker has to say about a Python file of the project.
    ///
    /// Returned with the file's suppression comments *not* applied: they are
    /// applied where the type checker applies its own (see
    /// [`ty_python_semantic::check_file_with`]), so that one `ty: ignore`
    /// silences either kind of diagnostic and counts as used either way.
    fn check_python_file(&self, db: &dyn Db, file: ProgramFile<'_>) -> Vec<Diagnostic>;

    /// The module the project points `DJANGO_SETTINGS_MODULE` at, if it names one.
    ///
    /// The type checker types `settings.NAME` off that module, and it is worked
    /// out from the project's files — which is why the answer comes from here
    /// rather than from the type checker itself. See
    /// [`ty_python_semantic::django_settings`].
    ///
    /// Must be answered by a Salsa query, or an edit to the script that names the
    /// module leaves every type inferred from it stale.
    fn django_settings_file(&self, db: &dyn Db) -> Option<File>;
}

/// Controls discovery of indexed project members.
///
/// Disabling indexing still allows imports and analysis of eligible open files.
#[derive(Default, Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub enum ProjectIndexing {
    /// Discover files beneath the project root, applying the project's file filters.
    #[default]
    ProjectRoot,
    /// Discover files from explicit paths, applying the project's file filters.
    Paths(ExplicitCheckPaths),
    /// Keep indexed membership empty, including when files are opened or created.
    Disabled,
}

/// A progress reporter.
pub trait ProgressReporter: Send + Sync {
    /// Initialize the reporter with the number of files.
    fn set_files(&mut self, files: usize);

    /// Report the completion of checking a given file along with its diagnostics.
    fn report_checked_file(&self, db: &ProjectDatabase, file: File, diagnostics: &[Diagnostic]);

    /// Reports settings or IO related diagnostics. The diagnostics
    /// can belong to different files or no file at all.
    /// But it's never a file for which [`Self::report_checked_file`] gets called.
    fn report_diagnostics(&mut self, db: &ProjectDatabase, diagnostics: Vec<Diagnostic>);
}

/// An owned progress reporter for a project or standalone-script uv metadata request.
///
/// The worker calls [`Self::started`] and [`Self::finished`] around each uv invocation. The reporter
/// stays alive across rescheduled requests. The host calls [`Self::completed`] after handling the
/// final result, or drops the reporter if the request is abandoned.
/// Background synchronization may move the reporter between threads and outlive the operation that
/// scheduled it. Implementations must not retain a database because doing so could keep a cancelled
/// database snapshot alive until synchronization finishes.
pub trait UvSyncProgress: Send {
    /// Called immediately before running uv. Cancelled queued requests do not call this method.
    fn started(&mut self) {}

    /// Called when uv returns, including when it returns an error.
    fn finished(&mut self) {}

    /// Called after the final synchronization result is handled, including errors.
    /// Requests that are rescheduled keep their reporter without completing it.
    fn completed(self: Box<Self>) {}
}

/// Creates progress reporting when a project metadata refresh is scheduled.
pub type ProjectSyncProgressFactory<'a> =
    dyn Fn(&dyn Db, Project) -> Option<Box<dyn UvSyncProgress>> + 'a;

/// Reporter that collects all diagnostics into a `Vec`.
#[derive(Default)]
pub struct CollectReporter(std::sync::Mutex<Vec<Diagnostic>>);

impl CollectReporter {
    pub fn into_sorted(self, db: &dyn Db) -> Vec<Diagnostic> {
        let resolver: &dyn ruff_db::Db = db;
        ruff_db::diagnostic::sort_project_diagnostics(self.0.into_inner().unwrap(), &resolver)
    }
}

impl ProgressReporter for CollectReporter {
    fn set_files(&mut self, _files: usize) {}
    fn report_checked_file(&self, _db: &ProjectDatabase, _file: File, diagnostics: &[Diagnostic]) {
        if diagnostics.is_empty() {
            return;
        }

        self.0
            .lock()
            .unwrap()
            .extend(diagnostics.iter().map(Clone::clone));
    }

    fn report_diagnostics(&mut self, _db: &ProjectDatabase, diagnostics: Vec<Diagnostic>) {
        self.0.get_mut().unwrap().extend(diagnostics);
    }
}

#[salsa::tracked]
impl Project {
    /// Create a project from resolved metadata and settings.
    fn from_metadata(
        db: &dyn Db,
        metadata: ProjectMetadata,
        settings: Settings,
        program_settings: ProgramSettings,
        settings_diagnostics: Vec<OptionDiagnostic>,
    ) -> Self {
        program_settings.search_paths.try_register_static_roots(db);

        Project::builder(
            Box::new(metadata),
            Box::new(settings),
            program_settings,
            settings_diagnostics,
        )
        .durability(Durability::MEDIUM)
        .open_fileset_durability(Durability::LOW)
        .file_set_durability(Durability::LOW)
        .source_file_set_durability(Durability::LOW)
        .new(db)
    }

    /// what decides which of the project's files are checked, and how, see
    /// [`ProjectDatabase::frozen_copy`]
    fn check_inputs(self, db: &dyn Db) -> CheckInputs {
        CheckInputs {
            indexing: self.indexing_mode(db).clone(),
            check_mode: self.check_mode(db),
            verbose: self.verbose_flag(db),
            force_exclude: self.force_exclude_flag(db),
        }
    }

    fn copy_check_inputs(self, db: &mut dyn Db, inputs: CheckInputs) {
        self.set_indexing_mode(db).to(inputs.indexing);
        self.set_check_mode(db).to(inputs.check_mode);
        self.set_verbose_flag(db).to(inputs.verbose);
        self.set_force_exclude_flag(db).to(inputs.force_exclude);
    }

    /// Permanently freezes the most heavily read immutable project and program inputs.
    ///
    /// This is intentionally not exhaustive.
    fn freeze(self, db: &mut dyn Db) {
        let durability = Durability::NEVER_CHANGE;
        let program_settings = self.program_settings(db).clone();
        let metadata = Box::new(self.metadata(db).clone());
        let settings = Box::new(self.settings(db).clone());
        let indexing = self.indexing_mode(db).clone();
        let check_mode = self.check_mode(db);
        let verbose = self.verbose_flag(db);
        let force_exclude = self.force_exclude_flag(db);

        self.set_metadata(db)
            .with_durability(durability)
            .to(metadata);
        self.set_settings(db)
            .with_durability(durability)
            .to(settings);
        self.set_program_settings(db)
            .with_durability(durability)
            .to(program_settings);
        self.set_indexing_mode(db)
            .with_durability(durability)
            .to(indexing);
        self.set_check_mode(db)
            .with_durability(durability)
            .to(check_mode);
        self.set_verbose_flag(db)
            .with_durability(durability)
            .to(verbose);
        self.set_force_exclude_flag(db)
            .with_durability(durability)
            .to(force_exclude);

        IndexedFiles::freeze(db, self);
        IndexedFiles::freeze_source(db, self);
    }

    #[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
    pub fn program(self, db: &dyn Db) -> Program<'_> {
        Program::from_settings(db, self.program_settings(db))
    }

    /// Extract dependency information for the resolved Python environment. Unrelated settings and
    /// source ranges do not invalidate import inference when the extracted information is equal.
    #[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
    pub(crate) fn dependency_metadata(
        self,
        db: &dyn Db,
    ) -> Result<Option<Box<DependencyMetadata>>, DependencyMetadataError> {
        let metadata = self.metadata(db);
        let Some(workspace) = metadata.uv_workspace_metadata() else {
            tracing::debug!(
                "Skipping dependency checks for '{}': no uv workspace metadata is available",
                metadata.root(),
            );
            return Ok(None);
        };
        let environment = workspace
            .environment()
            .ok_or(DependencyMetadataError::MissingEnvironment)?;
        // Track the path before resolving it, so a synced change can invalidate the result.
        if let Ok(directory) = system_path_to_directory(db, environment) {
            let _ = directory.revision(db);
        }
        let canonical_environment =
            db.system()
                .canonicalize_path(environment)
                .map_err(|error| {
                    // If `.venv` points to `env`, deleting `env` makes this fail before we read
                    // the target's directory status below. Salsa then drops that dependency,
                    // so recreating `env` and syncing only its path won't invalidate the cached
                    // error. Retry on the next revision so dependency checks can recover.
                    db.report_untracked_read();
                    DependencyMetadataError::InvalidEnvironment {
                        path: environment.to_path_buf(),
                        message: error.to_string().into(),
                    }
                })?;
        // Changes may be reported for the canonical target instead of the symlink.
        let _ = system_path_to_directory(db, &canonical_environment);
        let program_settings = self.program_settings(db);
        let selected_environment = program_settings
            .python_environment
            .as_ref()
            .map_err(|error| DependencyMetadataError::EnvironmentResolution(error.message.clone()))?
            .as_ref()
            .ok_or(DependencyMetadataError::MissingSelectedEnvironment)?;

        // An explicit Python environment can override uv's selection. Its installed modules may
        // belong to different distributions, so uv's ownership map cannot describe those imports.
        if selected_environment.sys_prefix().as_std_path() != canonical_environment.as_std_path() {
            return Err(DependencyMetadataError::EnvironmentMismatch {
                selected: selected_environment.sys_prefix().to_path_buf(),
                selected_origin: selected_environment.origin().to_string().into(),
                uv: canonical_environment,
            });
        }

        workspace
            .dependency_metadata()
            .map(|metadata| Some(Box::new(metadata)))
    }

    /// returns whether the settings differ from the ones the program had
    pub fn update_program(self, db: &mut dyn Db, settings: ProgramSettings) -> bool {
        if self.program_settings(db) == &settings {
            return false;
        }
        settings.search_paths.try_register_static_roots(db);
        self.set_program_settings(db).to(settings);
        true
    }

    /// Update or clear the environment error while retaining the last working search paths.
    ///
    /// returns whether the program settings changed
    fn update_environment_error(self, db: &mut dyn Db, error: &ToProgramSettingsError) -> bool {
        let mut settings = self.program_settings(db).clone();
        let last_usable = match settings.python_environment {
            Ok(environment) => environment,
            Err(error) => error.last_usable,
        };
        settings.python_environment = match error {
            ToProgramSettingsError::PythonEnvironment(error) => Err(PythonEnvironmentError {
                message: error.to_string().into(),
                last_usable,
            }),
            _ => Ok(last_usable),
        };
        self.update_program(db, settings)
    }

    pub fn root(self, db: &dyn Db) -> &SystemPath {
        self.metadata(db).root()
    }

    pub fn name(self, db: &dyn Db) -> &str {
        self.metadata(db).name()
    }

    /// Returns the resolved linter rules for the project.
    ///
    /// This is a salsa query to prevent re-computing queries if other, unrelated
    /// settings change. For example, we don't want that changing the terminal settings
    /// invalidates any type checking queries.
    #[salsa::tracked(returns(deref), heap_size=ruff_memory_usage::heap_size)]
    pub fn rules(self, db: &dyn Db) -> Arc<RuleSelection> {
        self.settings(db).to_rules()
    }

    /// Returns whether `path` is included by the indexing policy and project file filters.
    ///
    /// Unlike [Self::files], this method does not respect `.gitignore` files. It only checks
    /// the project's include and exclude settings as well as the paths that were passed to `ty check <paths>`.
    /// This means, that this method is an over-approximation of `Self::files` and may return `true` for paths
    /// that won't be included when checking the project because they're ignored in a `.gitignore` file.
    pub fn is_file_included(self, db: &dyn Db, path: &SystemPath) -> IncludeResult {
        ProjectFilesFilter::from_project(db, self)
            .is_file_included(path, GlobFilterCheckMode::Adhoc)
    }

    /// whether `file` is source of this project by its configuration, whatever paths the
    /// current run was restricted to
    fn is_source_file(self, db: &dyn Db, file: File) -> bool {
        let Some(path) = file.path(db).as_system_path() else {
            return true;
        };
        if !matches!(
            self.settings(db)
                .src()
                .files
                .is_file_included(path, GlobFilterCheckMode::Adhoc),
            IncludeResult::Included { .. }
        ) {
            return false;
        }
        // read as a file of the database, so that a build writing a manifest later is noticed by
        // whichever query asked
        let root = self.root(db);
        !path
            .ancestors()
            .skip(1)
            .take_while(|directory| *directory != root)
            .any(|directory| {
                system_path_to_file(db, directory.join(build_output::BUILD_MANIFEST)).is_ok()
            })
    }

    fn is_directory_included(self, db: &dyn Db, path: &SystemPath) -> bool {
        matches!(
            ProjectFilesFilter::from_project(db, self)
                .is_directory_included(path, GlobFilterCheckMode::Adhoc),
            IncludeResult::Included { .. }
        )
    }

    /// Rediscovers this project from `path` and applies its metadata and settings.
    /// If discovery fails, the project is left unchanged.
    fn rediscover(
        self,
        db: &mut dyn Db,
        path: &SystemPath,
        workspace: uv::UvWorkspace,
    ) -> Result<ProjectReloadResult, ProjectMetadataError> {
        let metadata = self.metadata(db).rediscover(db.system(), path, workspace)?;
        Ok(self.apply_rediscovered_metadata(db, metadata).reload)
    }

    /// applies the metadata and settings of the project as it was rediscovered, and says what
    /// that changed
    fn apply_rediscovered_metadata(
        self,
        db: &mut dyn Db,
        metadata: ProjectMetadata,
    ) -> AppliedMetadata {
        metadata.try_add_project_root(db);
        let merged_options = metadata.to_merged_options();

        let (program_changed, program_settings_diagnostics) = match merged_options
            .to_program_settings(db.system(), db.vendored(), &FallibleStrategy)
        {
            Ok((program_settings, diagnostics)) => {
                (self.update_program(db, program_settings), diagnostics)
            }
            Err(error) => {
                tracing::error!(
                    "Failed to convert metadata to program settings, \
                         continuing without applying them: {error}"
                );
                (self.update_environment_error(db, &error), Vec::new())
            }
        };

        let (settings, mut settings_diagnostics) =
            match merged_options.to_settings(db, &FallibleStrategy) {
                Ok((settings, diagnostics)) => (Some(settings), diagnostics),
                Err(error) => {
                    tracing::warn!(
                        "Keeping old project configuration because loading the new \
                         settings failed with: {error}"
                    );
                    (None, vec![error.into_diagnostic()])
                }
            };
        settings_diagnostics.extend(
            program_settings_diagnostics
                .into_iter()
                .map(|diagnostic| diagnostic.into_diagnostic(db)),
        );

        let diagnostics_changed = self.update_settings_diagnostics(db, settings_diagnostics);

        tracing::debug!("Reloading project after structural change");
        let reload = self.reload(db, metadata, settings);
        AppliedMetadata {
            reload,
            database_changed: program_changed
                || diagnostics_changed
                || matches!(reload, ProjectReloadResult::Changed { .. }),
        }
    }

    /// Reload the project after its metadata or settings have changed.
    pub fn reload(
        self,
        db: &mut dyn Db,
        metadata: ProjectMetadata,
        settings: Option<Settings>,
    ) -> ProjectReloadResult {
        tracing::debug!("Reloading project");
        let metadata_changed = &metadata != self.metadata(db);
        let root_changed = metadata.root() != self.root(db);
        let (settings_changed, files_changed) = if let Some(settings) = settings
            && self.settings(db) != &settings
        {
            let files_changed = root_changed || settings.src() != self.settings(db).src();
            self.set_settings(db).to(Box::new(settings));
            (true, files_changed)
        } else {
            (false, root_changed)
        };

        if files_changed {
            // The project file set only depends on the project root, explicit check paths,
            // force-exclude, and `src` settings. Check paths and force-exclude are updated
            // through their own setters, so a config reload only needs to reindex when the
            // root or resolved `src` settings changed.
            self.reload_files(db);
        }

        if metadata_changed {
            self.set_metadata(db).to(Box::new(metadata));
        }

        if metadata_changed || settings_changed {
            ProjectReloadResult::Changed { files_changed }
        } else {
            ProjectReloadResult::Unchanged
        }
    }

    /// Replace stored settings diagnostics after recomputing the settings or program settings.
    /// Returns whether the diagnostics changed.
    pub fn update_settings_diagnostics(
        self,
        db: &mut dyn Db,
        settings_diagnostics: Vec<OptionDiagnostic>,
    ) -> bool {
        if self.settings_diagnostics(db) == settings_diagnostics {
            return false;
        }
        self.set_settings_diagnostics(db).to(settings_diagnostics);
        true
    }

    /// Returns the effective check mode, which may differ from the one explicitly requested.
    ///
    /// Specifically, when indexing is disabled, project-wide checks cover only open files.
    fn effective_check_mode(self, db: &dyn Db) -> CheckMode {
        match self.indexing_mode(db) {
            ProjectIndexing::Disabled => CheckMode::OpenFiles,
            ProjectIndexing::ProjectRoot | ProjectIndexing::Paths(_) => self.check_mode(db),
        }
    }

    /// Checks the project and its dependencies according to the project's check mode.
    fn check(self, db: &ProjectDatabase, reporter: &mut dyn ProgressReporter) {
        let project_span = tracing::debug_span!("Project::check");
        let _span = project_span.enter();

        tracing::debug!(
            "Checking {} in project '{name}'",
            self.effective_check_mode(db),
            name = self.name(db)
        );

        let mut diagnostics = self.check_settings(db);

        let files = ProjectFiles::new(db, self);

        // the project's files that are not python. a django template is never handed
        // to the type checker — it is not in the file set above and is never parsed as
        // python — but it is part of the project, so it is checked here
        let checker = db.project_checker();
        let other_language: Vec<File> =
            checker.map(|checker| checker.files(db)).unwrap_or_default();

        reporter.set_files(files.len() + other_language.len());

        diagnostics.extend_from_slice(files.diagnostics());

        reporter.report_diagnostics(db, diagnostics);

        let reporter: &dyn ProgressReporter = reporter;
        let open_files = self.open_files(db);
        let check_start = ruff_db::Instant::now();
        let initial_full_check =
            matches!(files, ProjectFiles::Indexed(_)) && !db.has_completed_full_check();

        files.check_in_parallel(db, initial_full_check, |db, file| {
            db.unwind_if_revision_cancelled();

            if db.uv_environments().is_initialization_pending(db, file) {
                tracing::debug!(
                    "Deferring diagnostics for `{}` until its first uv sync completes",
                    file.path(db)
                );
                reporter.report_checked_file(db, file, &[]);
                return;
            }

            let check_file_span = tracing::debug_span!(parent: &project_span, "check_file", ?file);
            let _entered = check_file_span.entered();
            let program_file = db.program_file(file);

            match check_program_file(db, program_file) {
                Ok(diagnostics) => {
                    reporter.report_checked_file(db, file, diagnostics);

                    // This is outside `check_file_impl` to avoid that opening or closing
                    // a file invalidates the `check_file_impl` query of every file!
                    // Scripts with invalid settings are never parsed by `check_file_impl`, so
                    // they have no AST to clear.
                    if !open_files.contains(&file)
                        && Script::for_file(db, file)
                            .is_none_or(|script| script.has_valid_settings(db))
                    {
                        let python_file = program_file.python_file(db);
                        // The module has already been parsed by `check_file_impl`.
                        // We only retrieve it here so that we can call `clear` on it.
                        let parsed = parsed_module(db, python_file);

                        // Drop the AST now that we are done checking this file. It is not currently open,
                        // so it is unlikely to be accessed again soon. If any queries need to access the AST
                        // from across files, it will be re-parsed.
                        parsed.clear();
                    }
                }
                Err(diagnostic) => {
                    reporter.report_checked_file(db, file, &[diagnostic]);
                }
            }
        });

        if let Some(checker) = checker {
            other_language
                .into_par_iter()
                .for_each_with_project_db(db, |db, file| {
                    db.unwind_if_revision_cancelled();

                    let check_file_span =
                        tracing::debug_span!(parent: &project_span, "check_file", ?file);
                    let _entered = check_file_span.entered();

                    reporter.report_checked_file(db, file, &checker.check_file(db, file));
                });
        }

        // A cancelled check unwinds before this point, so its retry can still start large files first.
        if initial_full_check {
            db.mark_full_check_completed();
        }

        tracing::debug!(
            "Checking all files took {:.3}s",
            check_start.elapsed().as_secs_f64(),
        );
    }

    /// Opens a file in the project.
    pub fn open_file(self, db: &mut dyn Db, file: File) {
        tracing::debug!("Opening file `{}`", file.path(db));

        let mut open_files = self.take_open_files(db);
        open_files.insert(file);
        self.set_open_files(db, open_files);
    }

    /// Closes a file in the project.
    pub fn close_file(self, db: &mut dyn Db, file: File) -> bool {
        tracing::debug!("Closing file `{}`", file.path(db));

        let mut open_files = self.take_open_files(db);
        let removed = open_files.remove(&file);
        self.set_open_files(db, open_files);

        removed
    }

    pub fn set_included_paths(self, db: &mut dyn Db, paths: Vec<SystemPathBuf>) {
        tracing::debug!("Setting included paths: {paths}", paths = paths.len());

        self.set_indexing(
            db,
            if paths.is_empty() {
                ProjectIndexing::ProjectRoot
            } else {
                ProjectIndexing::Paths(ExplicitCheckPaths::new(paths))
            },
        );
    }

    /// Changes project-file discovery and invalidates any previously indexed membership.
    fn set_indexing(self, db: &mut dyn Db, indexing: ProjectIndexing) {
        self.set_indexing_mode(db).to(indexing);
        self.reload_files(db);
    }

    pub fn set_verbose(self, db: &mut dyn Db, verbose: bool) {
        if self.verbose_flag(db) != verbose {
            self.set_verbose_flag(db).to(verbose);
        }
    }

    pub fn verbose(self, db: &dyn Db) -> bool {
        self.verbose_flag(db)
    }

    pub fn set_force_exclude(self, db: &mut dyn Db, force: bool) {
        if self.force_exclude_flag(db) != force {
            self.set_force_exclude_flag(db).to(force);
        }
    }

    pub fn force_exclude(self, db: &dyn Db) -> bool {
        self.force_exclude_flag(db)
    }

    /// Returns the paths that should be checked, sorted by path component.
    ///
    /// The default is to check the entire project in which case this method returns
    /// the project root. However, users can specify to only check specific sub-folders or
    /// even files of a project by using `ty check <paths>`. In that case, this method
    /// returns the provided absolute paths.
    ///
    /// Note: The CLI doesn't prohibit users from specifying paths outside the project root.
    /// This can be useful to check arbitrary files, but it isn't something we recommend.
    /// We should try to support this use case but it's okay if there are some limitations around it.
    fn included_paths_or_root(self, db: &dyn Db) -> &[SystemPathBuf] {
        match self.indexing_mode(db) {
            ProjectIndexing::ProjectRoot => std::slice::from_ref(&self.metadata(db).root),
            ProjectIndexing::Paths(paths) => &paths.0,
            ProjectIndexing::Disabled => &[],
        }
    }

    /// Returns the open files in the project.
    fn open_files(self, db: &dyn Db) -> &FxHashSet<File> {
        self.open_fileset(db)
    }

    /// Sets the open files in the project.
    #[tracing::instrument(level = "debug", skip(self, db))]
    pub fn set_open_files(self, db: &mut dyn Db, open_files: FxHashSet<File>) {
        tracing::debug!("Set open project files (count: {})", open_files.len());

        self.set_open_fileset(db).to(open_files);
    }

    /// Permanently marks the project as never having open files, so reads of the
    /// open-file state record no salsa dependency. Any later write panics.
    fn freeze_open_files(self, db: &mut dyn Db) {
        self.set_open_fileset(db)
            .with_durability(Durability::NEVER_CHANGE)
            .to(FxHashSet::default());
    }

    /// This takes the open files from the project and returns them.
    fn take_open_files(self, db: &mut dyn Db) -> FxHashSet<File> {
        tracing::debug!("Take open project files");

        // Salsa will cancel any pending queries and remove its own reference to `open_files`
        // so that the reference counter to `open_files` now drops to 1.
        self.set_open_fileset(db).to(FxHashSet::default())
    }

    /// returns whether the file was one of the project's
    #[tracing::instrument(level = "debug", skip(self, db))]
    pub fn remove_file(self, db: &mut dyn Db, file: File) -> bool {
        tracing::debug!(
            "Removing file `{}` from project `{}`",
            file.path(db),
            self.name(db)
        );

        let Some(mut index) = IndexedFiles::indexed_mut(db, self) else {
            return false;
        };

        index.remove(file)
    }

    /// Removes all indexed project files under `paths`, and returns whether there were any.
    ///
    /// This is a no-op if the project files are still lazily indexed.
    #[tracing::instrument(level = "debug", skip(self, db, paths))]
    fn remove_files_under<P, I>(self, db: &mut dyn Db, paths: I) -> bool
    where
        I: IntoIterator<Item = P>,
        P: AsRef<SystemPath>,
    {
        let paths = deduplicate_nested_paths(
            paths
                .into_iter()
                .map(|path| SystemPath::absolute(path, db.system().current_directory())),
        )
        .collect::<BTreeSet<_>>();

        if paths.is_empty() {
            return false;
        }

        if self.file_set(db).is_lazy() {
            return false;
        }

        let files_to_remove = {
            let files = self.files(db);
            files
                .iter()
                .filter(|file| {
                    file.path(db).as_system_path().is_some_and(|file_path| {
                        paths
                            .range(..=file_path.to_path_buf())
                            .next_back()
                            .is_some_and(|path| file_path.starts_with(path))
                    })
                })
                .collect::<Vec<_>>()
        };

        if files_to_remove.is_empty() {
            return false;
        }

        let Some(mut index) = IndexedFiles::indexed_mut(db, self) else {
            return false;
        };

        for file in files_to_remove {
            index.remove(file);
        }
        index.did_change()
    }

    /// returns whether the file was not already one of the project's, as a script if `is_script`
    /// and as a module if not
    fn add_file(self, db: &mut dyn Db, file: File, is_script: bool) -> bool {
        tracing::debug!(
            "Adding file `{}` to project `{}`",
            file.path(db),
            self.name(db)
        );

        let Some(mut index) = IndexedFiles::indexed_mut(db, self) else {
            return false;
        };

        index.insert(file, is_script);
        index.did_change()
    }

    /// Replaces the diagnostics from indexing the project files with `diagnostics`, and returns
    /// whether they differ from the ones it had.
    ///
    /// This is a no-op if the project files haven't been indexed yet.
    fn replace_index_diagnostics(self, db: &mut dyn Db, diagnostics: Vec<Diagnostic>) -> bool {
        // Check before acquiring a mutable index, which cancels pending queries.
        match self.file_set(db).get() {
            Index::Lazy(_) => return false,
            Index::Indexed(index) if index.diagnostics() == diagnostics => return false,
            Index::Indexed(_) => {}
        }

        let Some(mut index) = IndexedFiles::indexed_mut(db, self) else {
            return false;
        };

        index.set_diagnostics(diagnostics);
        index.did_change()
    }

    /// Returns whether `path` itself is an explicit check path.
    ///
    /// Including a parent directory does not count as explicitly including the file.
    fn is_file_explicitly_included(self, db: &dyn Db, path: &SystemPath) -> bool {
        self.included_paths_or_root(db)
            .binary_search_by(|root| root.as_path().cmp(path))
            .is_ok()
    }

    /// Returns the files belonging to this project.
    pub fn files(self, db: &dyn Db) -> Indexed<'_> {
        let files = self.file_set(db);

        match files.get() {
            Index::Lazy(vacant) => {
                let _entered =
                    tracing::debug_span!("Project::index_files", project = %self.name(db))
                        .entered();
                let start = ruff_db::Instant::now();

                let walker = ProjectFilesWalker::full();
                let (files, diagnostics) = walker.collect_vec(db);

                tracing::info!(
                    "Indexed {} file(s) in {:.3}s",
                    files.len(),
                    start.elapsed().as_secs_f64()
                );
                vacant.set(files, diagnostics)
            }
            Index::Indexed(indexed) => indexed,
        }
    }

    /// the files of the project as its root and `src` configuration make it, whatever paths the
    /// current run was restricted to
    ///
    /// `ty check <paths>` chooses which files are reported on, not what the program is. a
    /// reading of the whole program, like the settings module a django project's `manage.py`
    /// names, has to see every file plain `ty check` sees, or a file's diagnostics would depend
    /// on which other files were named beside it. this is [`Self::files`] when no check paths
    /// narrow the project, and otherwise a walk of its own, made the first time it is asked for
    pub fn source_files(self, db: &dyn Db) -> Indexed<'_> {
        // indexing that is disabled leaves the project without files, which a walk of its own
        // would defeat
        if matches!(
            self.indexing_mode(db),
            ProjectIndexing::ProjectRoot | ProjectIndexing::Disabled
        ) {
            return self.files(db);
        }

        match self.source_file_set(db).get() {
            Index::Lazy(vacant) => {
                let _entered =
                    tracing::debug_span!("Project::index_source_files", project = %self.name(db))
                        .entered();
                let start = ruff_db::Instant::now();

                // a walk's diagnostics are the checked files' to report, and the files the check
                // paths leave out are no file's to report on
                let (files, _) = ProjectFilesWalker::source().collect_vec(db);

                tracing::info!(
                    "Indexed {} source file(s) in {:.3}s",
                    files.len(),
                    start.elapsed().as_secs_f64()
                );
                vacant.set(files, Vec::new())
            }
            Index::Indexed(indexed) => indexed,
        }
    }

    /// returns whether the files of [`Self::source_files`] had been indexed apart from the
    /// checked files, and so are walked again when next asked for
    fn forget_source_files(self, db: &mut dyn Db) -> bool {
        if self.source_file_set(db).is_lazy() {
            return false;
        }
        self.set_source_file_set(db).to(IndexedFiles::lazy());
        true
    }

    /// Returns all scripts in the project, including explicitly opened scripts.
    ///
    /// Scripts are identified solely by the presence of a PEP 723 script metadata block.
    /// For open files, this includes unsaved changes.
    pub fn script_files(self, db: &dyn Db) -> ScriptFiles<'_> {
        ScriptFiles {
            db,
            indexed: self.files(db),
            open_files: self.open_files(db),
        }
    }

    /// Returns the scripts whose uv environments need preparing at startup or after a reload.
    pub fn scripts_to_synchronize(self, db: &dyn Db) -> Vec<File> {
        // Discovering scripts reads every project file. Keep the index lazy when
        // no environment synchronization will be requested.
        if self.metadata(db).script_uv_override() == Some(false) {
            return Vec::new();
        }
        self.script_files(db).iter().collect()
    }

    /// returns whether the files had been indexed, and so are indexed again when next asked for
    fn reload_files(self, db: &mut dyn Db) -> bool {
        tracing::debug!("Reloading files for project `{}`", self.name(db));

        let forgot_source = self.forget_source_files(db);
        if self.file_set(db).is_lazy() {
            return forgot_source;
        }
        // Force a re-index of the files in the next revision.
        self.set_file_set(db).to(IndexedFiles::lazy());
        true
    }

    /// Check if the project's settings have any issues
    pub fn check_settings(&self, db: &dyn Db) -> Vec<Diagnostic> {
        let metadata = self.metadata(db);
        let uv_diagnostic = metadata.uv_diagnostic(db).or_else(|| {
            let workspace = metadata.uv_workspace_metadata()?;
            let error = self.dependency_metadata(db).as_ref().err()?;
            let mut diagnostic = error.to_diagnostic(DependencyProjectKind::Project);
            if let Ok(file) =
                system_path_to_file(db, workspace.workspace_root().join("pyproject.toml"))
            {
                let mut annotation = Annotation::primary(Span::from(file));
                annotation.hide_snippet(true);
                diagnostic.annotate(annotation);
            }
            Some(diagnostic)
        });

        // an entry naming a declaration is resolved against the environment, which the
        // settings are what decide, so it is checked once they are in place
        let env = ProgramEnvironment::from_program(self.program(db));
        let marker_diagnostics =
            return_value_marker_diagnostics(db, metadata.to_merged_options().options(), &env);

        self.settings_diagnostics(db)
            .iter()
            .chain(&marker_diagnostics)
            .map(OptionDiagnostic::to_diagnostic)
            .chain(uv_diagnostic)
            .chain(baseline::settings_diagnostic(db))
            .collect()
    }
}

/// The paths passed to `ty check`, sorted by path component.
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub struct ExplicitCheckPaths(Box<[SystemPathBuf]>);

impl ExplicitCheckPaths {
    fn new(mut paths: Vec<SystemPathBuf>) -> Self {
        paths.sort_unstable();
        Self(paths.into_boxed_slice())
    }
}

/// An iterable view of a project's scripts.
pub struct ScriptFiles<'db> {
    db: &'db dyn Db,
    indexed: Indexed<'db>,
    open_files: &'db FxHashSet<File>,
}

impl ScriptFiles<'_> {
    /// Iterates over the scripts without duplicates.
    pub fn iter(&self) -> impl Iterator<Item = File> + '_ {
        let indexed = self.indexed.scripts();
        indexed.iter().copied().chain(
            self.open_files.iter().copied().filter(move |file| {
                !indexed.contains(file) && script_tag(self.db, *file).is_some()
            }),
        )
    }
}

fn check_file(db: &dyn Db, file: File) -> Vec<Diagnostic> {
    if !should_report_diagnostics(db, file) {
        return Vec::new();
    }

    check_file_ignoring_check_mode(db, file)
}

/// Everything wrong with `file`, whether or not the check mode reports it.
///
/// For a caller that names the files it needs checked rather than asking what the project reports.
/// A re-stage into a running program has to refuse a file that does not check whether or not an
/// editor is holding it, and [`ProjectDatabase::check_file`] answers nothing for a file outside the
/// mode's set — which under [`CheckMode::OpenFiles`] is every file the editor has closed.
///
/// Every file `should_check_file` accepts can be checked, once a script's first environment is
/// there: until then it reports nothing.
pub fn check_file_ignoring_check_mode(db: &dyn Db, file: File) -> Vec<Diagnostic> {
    if !should_check_file(db, file) || db.uv_environments().is_initialization_pending(db, file) {
        return Vec::new();
    }

    check_program_file(db, db.program_file(file))
        .map(<[Diagnostic]>::to_vec)
        .unwrap_or_else(|diagnostic| vec![diagnostic])
}

/// Returns whether semantic checking and semantic diagnostics should run for `file`.
///
/// Scripts with invalid configuration still produce configuration diagnostics and retain a program
/// for editor operations, but their semantic diagnostics must not be reported.
/// Call this outside Salsa queries because uv initialization progress is untracked.
pub fn should_check_semantics(db: &dyn Db, file: File) -> bool {
    if !should_report_diagnostics(db, file) {
        return false;
    }

    let Some(script) = Script::for_file(db, file) else {
        return true;
    };

    script.has_valid_settings(db)
}

/// Whether this is a first-party file, independently of which files receive diagnostics.
#[salsa::tracked(returns(copy))]
pub(crate) fn is_project_file(db: &dyn Db, file: File) -> bool {
    if file.path(db).is_vendored_path() {
        return false;
    }

    let project = db.project();
    // Indexed files should not depend on changes to the open-file set.
    project.files(db).contains(file) || project.open_files(db).contains(&file)
}

/// In open-files mode, only report diagnostics while the file is open, even if
/// we already collected them while resolving an import.
///
/// Call this outside Salsa queries because uv initialization progress is untracked.
pub fn should_report_diagnostics(db: &dyn Db, file: File) -> bool {
    let project = db.project();
    if project.effective_check_mode(db) == CheckMode::OpenFiles
        && !project.open_files(db).contains(&file)
    {
        tracing::trace!(
            "Not reporting diagnostics for {} because it is not open",
            file.path(db)
        );
        return false;
    }

    should_check_file(db, file) && !db.uv_environments().is_initialization_pending(db, file)
}

fn should_check_file(db: &dyn Db, file: File) -> bool {
    match file.path(db) {
        FilePath::System(_) => should_check_system_file(db, file),
        FilePath::SystemVirtual(_) => true,
        FilePath::Vendored(path) => {
            tracing::trace!("Not checking {path} because it is a vendored path");
            false
        }
    }
}

/// Returns whether to collect diagnostics for a system file.
///
/// Both modes check open files. For closed files, [`CheckMode::OpenFiles`] uses the
/// language server's inclusion rules and [`CheckMode::AllFiles`] uses the project index.
///
/// This query provides a per-file backdating boundary around the project-wide file sets. Updating
/// either set can revalidate this query, but Salsa can backdate unchanged results before invalidation
/// reaches semantic-index and type-inference queries.
#[salsa::tracked(returns(copy))]
fn should_check_system_file(db: &dyn Db, file: File) -> bool {
    let project = db.project();
    let path = file
        .path(db)
        .as_system_path()
        .expect("Expected a system file");

    // NOTE: The tracing messages below were added because whether a file should be checked or not
    // can sometimes be at the root of confusing UX like "diagnostics all of a sudden stopped
    // working." Having a trace message indicating why a particular file isn't being checked can
    // be quite helpful for narrowing down the issue. The messages are at TRACE because they are
    // extremely noisy.

    match project.check_mode(db) {
        CheckMode::OpenFiles => {
            // Check the path first so we don't walk the project or depend on the open file set
            // for included files. Opening or closing one can then reuse its index and inferred types.
            let should_check = project.is_file_included(db, path).is_included()
                || project.open_files(db).contains(&file);
            if !should_check {
                tracing::trace!(
                    "Not checking {path} because check mode is `OpenFiles` \
                     and it is neither included nor open"
                );
            }
            should_check
        }
        CheckMode::AllFiles => {
            // We also check the open file set. In theory, we shouldn't need to do this since it is
            // accounted for by the virtual file check (for the case when a file wants to be checked
            // but isn't saved to disk yet). However, not all clients follow the LSP convention that
            // URIs for documents not on disk yet use the `untitled://...` scheme. That is, we assume
            // that a `file://...` scheme corresponds to a saved file on disk, and anything else is
            // "virtual." For example, neovim uses `file://...` even for an open buffer that does not
            // correspond to a file saved to disk yet.
            let should_check =
                project.files(db).contains(file) || project.open_files(db).contains(&file);
            if !should_check {
                tracing::trace!(
                    "Not checking {path} because check mode is `AllFiles` \
                     and it is not a virtual path, in the project files \
                     or in the open file set"
                );
            }
            should_check
        }
    }
}

/// what applying a rediscovered project's metadata changed
struct AppliedMetadata {
    /// what changed of the project's metadata and settings
    reload: ProjectReloadResult,

    /// whether anything the database answers from changed: the metadata and settings, the program
    /// settings or the settings diagnostics
    database_changed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectReloadResult {
    /// Neither project metadata nor settings changed.
    Unchanged,
    /// Project metadata or settings changed.
    Changed {
        /// Whether the indexed project files changed.
        files_changed: bool,
    },
}

fn check_program_file<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> Result<&'db [Diagnostic], Diagnostic> {
    let start = ruff_db::Instant::now();

    // Prefetching runs outside of the file-scoped Salsa query, allowing us to check
    // scopes in parallel while retaining cached inference for the outer file.
    let result = prefetch::prefetch_scopes(db, file)
        .and_then(|()| check_file_impl(db, file).map_err(Clone::clone));

    let elapsed = start.elapsed();
    if elapsed >= Duration::from_millis(100) {
        tracing::info!(
            "Checking file `{path}` took more than 100ms ({elapsed:?})",
            path = file.file(db).path(db)
        );
    }

    result
}

#[salsa::tracked(returns(as_deref), heap_size=ruff_memory_usage::heap_size)]
pub(crate) fn check_file_impl(
    db: &dyn Db,
    file: ProgramFile<'_>,
) -> Result<Box<[Diagnostic]>, Diagnostic> {
    let source_file = file.file(db);
    {
        let db = AssertUnwindSafe(db);
        match catch_panic(&**db, source_file, PanicActivity::Checking, || {
            let script = Script::for_file(*db, source_file);
            if let Some(script) = script
                && !script.has_valid_settings(*db)
            {
                return Ok(script.settings_diagnostics(*db).to_vec().into_boxed_slice());
            }

            // what a registered checker has to say about a python file is folded into
            // the type checker's own pass rather than reported beside it, so that the
            // file's suppression comments apply to both alike
            let external = db
                .project_checker()
                .map(|checker| checker.check_python_file(*db, file))
                .unwrap_or_default();

            let diagnostics = ty_python_semantic::check_file_with(*db, file, external)?;
            let Some(script) = script else {
                return Ok(diagnostics);
            };

            let settings_diagnostics = script.settings_diagnostics(*db);
            let dependency_diagnostic =
                script.dependency_metadata(*db).as_ref().err().map(|error| {
                    let mut diagnostic = error.to_diagnostic(DependencyProjectKind::Script);
                    let mut annotation = Annotation::primary(Span::from(source_file));
                    annotation.hide_snippet(true);
                    diagnostic.annotate(annotation);
                    diagnostic
                });
            if settings_diagnostics.is_empty() && dependency_diagnostic.is_none() {
                return Ok(diagnostics);
            }

            let mut diagnostics = diagnostics.into_vec();
            diagnostics.extend(settings_diagnostics.iter().cloned());
            diagnostics.extend(dependency_diagnostic);
            Ok(diagnostics.into_boxed_slice())
        }) {
            Ok(result) => result.map(|mut diagnostics| {
                baseline::demote_diagnostics(*db, source_file, &mut diagnostics);
                diagnostics
            }),
            Err(diagnostic) => Ok(Box::new([diagnostic])),
        }
    }
}

#[derive(Debug)]
enum ProjectFiles<'a> {
    OpenFiles(&'a FxHashSet<File>),
    Indexed(files::Indexed<'a>),
}

impl<'a> ProjectFiles<'a> {
    fn new(db: &'a dyn Db, project: Project) -> Self {
        match project.effective_check_mode(db) {
            CheckMode::OpenFiles => ProjectFiles::OpenFiles(project.open_files(db)),
            CheckMode::AllFiles => ProjectFiles::Indexed(project.files(db)),
        }
    }

    /// Checks the files in parallel, starting larger files first on the initial full check.
    fn check_in_parallel(
        &self,
        db: &ProjectDatabase,
        initial_full_check: bool,
        check: impl Fn(&ProjectDatabase, File) + Send + Sync,
    ) {
        #[derive(Clone, Copy)]
        enum Job {
            Index(KnownModule),
            Check(File),
        }

        if !initial_full_check || self.len() < 2 || rayon::current_num_threads() == 1 {
            let files: Vec<_> = self.into_iter().collect();
            files.into_par_iter().for_each_with_project_db(db, check);
            return;
        }

        // File discovery and type checking use separate thread pools. Indexing shared
        // stubs during file discovery could exceed TY_MAX_PARALLELISM, so queue them
        // first in the pool that checks project files.
        let files = self.largest_first(db);
        let jobs = prefetch::SHARED_STUBS
            .into_iter()
            .map(Job::Index)
            .chain(files.into_iter().map(Job::Check))
            .collect();

        parallel::schedule_in_order(jobs).for_each_with_project_db(db, |db, job| match job {
            Job::Index(module) => prefetch::prefetch_shared_stub(db, module),
            Job::Check(file) => check(db, file),
        });
    }

    fn largest_first(&self, db: &dyn Db) -> Vec<File> {
        let mut files: Vec<_> = self.into_iter().collect();

        // A large file started late can leave most workers idle. Discovery scans ordinary
        // sources for script tags, so their text is usually cached. Don't load notebooks just to sort.
        files.sort_by_cached_key(|&file| {
            db.unwind_if_revision_cancelled();
            let bytes = if ruff_db::source::is_notebook(db, file) {
                0
            } else {
                ruff_db::source::source_text(db, file).as_str().len()
            };
            std::cmp::Reverse(bytes)
        });

        files
    }

    fn diagnostics(&self) -> &[Diagnostic] {
        match self {
            ProjectFiles::OpenFiles(_) => &[],
            ProjectFiles::Indexed(files) => files.diagnostics(),
        }
    }

    fn len(&self) -> usize {
        match self {
            ProjectFiles::OpenFiles(open_files) => open_files.len(),
            ProjectFiles::Indexed(files) => files.len(),
        }
    }
}

impl<'a> IntoIterator for &'a ProjectFiles<'a> {
    type Item = File;
    type IntoIter = ProjectFilesIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        match self {
            ProjectFiles::OpenFiles(files) => ProjectFilesIter::OpenFiles(files.iter()),
            ProjectFiles::Indexed(files) => ProjectFilesIter::Indexed(files.into_iter()),
        }
    }
}

enum ProjectFilesIter<'db> {
    OpenFiles(hash_set::Iter<'db, File>),
    Indexed(files::IndexedIter<'db>),
}

impl Iterator for ProjectFilesIter<'_> {
    type Item = File;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            ProjectFilesIter::OpenFiles(files) => files.next().copied(),
            ProjectFilesIter::Indexed(files) => files.next(),
        }
    }
}

impl FusedIterator for ProjectFilesIter<'_> {}

/// Run `f`, the work of `activity` on `file`, and report a panic in it as a `panic` diagnostic
/// against the file rather than unwinding.
///
/// A cancellation is not a panic and is resumed, except for a panic propagated from a query
/// another thread was running, which is reported against this file too.
pub fn catch_panic<F, R>(
    db: &dyn Db,
    file: File,
    activity: PanicActivity,
    f: F,
) -> Result<R, Diagnostic>
where
    F: FnOnce() -> R + UnwindSafe,
{
    match ruff_db::panic::catch_unwind(f) {
        Ok(result) => Ok(result),
        Err(error) => {
            match error.payload.downcast_ref::<salsa::Cancelled>() {
                None => {
                    // Add a diagnostic (by not early returning) for
                    // any non Salsa panic (a bug in by)
                }
                Some(salsa::Cancelled::PropagatedPanic) => {
                    // Add a diagnostic for propagated Salsa panics. That is, query `A`
                    // running on thread `a` depends on query `B` running on thread `b`
                    // and query `B` panics. However, avoid adding such a diagnostic
                    // if query `B` panicked because of a cancellation by calling
                    // `unwind_if_revision_cancelled`.
                    //
                    // The propagated Salsa panic isn't very actionable for users,
                    // but it can be useful to know that file A failed to type check
                    // because file B panicked (both files will have a panic-diagnostic).
                    db.unwind_if_revision_cancelled();
                }

                // For any pending write or local cancellation, resume the panic to abort the outer query.
                Some(_) => {
                    error.resume_unwind();
                }
            }

            let message = error.to_diagnostic_message(activity, Some(file.path(db)));
            let mut diagnostic = Diagnostic::new(DiagnosticId::Panic, Severity::Fatal, message);
            diagnostic.add_bug_sub_diagnostics("%5Bpanic%5D");

            if let Some(backtrace) = error.backtrace {
                match backtrace.status() {
                    BacktraceStatus::Disabled => {
                        diagnostic.sub(SubDiagnostic::new(
                            SubDiagnosticSeverity::Info,
                            "run with `RUST_BACKTRACE=1` environment variable to show the full backtrace information",
                        ));
                    }
                    BacktraceStatus::Captured => {
                        diagnostic.sub(SubDiagnostic::new(
                            SubDiagnosticSeverity::Info,
                            format!("Backtrace:\n{backtrace}"),
                        ));
                    }
                    _ => {}
                }
            }

            if let Some(backtrace) = error.salsa_backtrace {
                salsa::attach(db, || {
                    diagnostic.sub(SubDiagnostic::new(
                        SubDiagnosticSeverity::Info,
                        backtrace.to_string(),
                    ));
                });
            }

            // Report an untracked read because Salsa didn't carry over
            // the dependencies of any query called by `f` because it panicked.
            db.report_untracked_read();

            Err(diagnostic)
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::db::Db as _;
    use crate::db::testing::TestDb;
    use crate::watch::{ChangeEvent, CreatedKind};
    use crate::{IncludeResult, ProjectDatabase, ProjectIndexing, ProjectMetadata};
    use crate::{catch_panic, check_file_impl};
    use ruff_db::diagnostic::DiagnosticId;
    use ruff_db::files::system_path_to_file;
    use ruff_db::panic::PanicActivity;
    use ruff_db::parsed::parsed_module;
    use ruff_db::source::source_text;
    use ruff_db::system::{
        DbWithTestSystem, DbWithWritableSystem as _, SystemPath, SystemPathBuf, TestSystem,
    };
    use ruff_db::testing::assert_function_query_was_not_run;
    use ty_python_core::semantic_index;
    use ty_python_semantic::Db as _;
    use ty_python_semantic::types::check_types;

    /// a query this file's work waited on panicked on another thread: that is a panic to
    /// report against this file too, not a cancellation to hand back to the caller
    #[test]
    fn a_panic_propagated_from_another_thread_is_reported() -> ruff_db::system::Result<()> {
        let project = ProjectMetadata::new("test", SystemPathBuf::from("/"));
        let mut db = TestDb::new(project);
        db.write_file("test.py", "")?;
        let file = system_path_to_file(&db, "test.py").unwrap();

        let caught = catch_panic(&db, file, PanicActivity::Transpiling, || {
            std::panic::resume_unwind(Box::new(salsa::Cancelled::PropagatedPanic))
        });

        let diagnostic = caught.expect_err("the propagated panic is reported");
        assert_eq!(diagnostic.id(), DiagnosticId::Panic);
        let message = diagnostic.headline_message();
        assert!(message.contains("when transpiling"), "{message}");
        Ok(())
    }

    /// a panic is a bug in by, so the report sends the user to basedpython's issue tracker
    #[test]
    fn a_panic_report_points_at_the_basedpython_issue_tracker() -> ruff_db::system::Result<()> {
        let project = ProjectMetadata::new("test", SystemPathBuf::from("/"));
        let mut db = TestDb::new(project);
        db.write_file("test.py", "")?;
        let file = system_path_to_file(&db, "test.py").unwrap();

        let caught = catch_panic(&db, file, PanicActivity::Checking, || {
            std::panic::resume_unwind(Box::new("a bug"))
        });

        let diagnostic = caught.expect_err("the panic is reported");
        let subs: Vec<String> = diagnostic
            .sub_diagnostics()
            .iter()
            .take(2)
            .map(|sub| sub.concise_message().to_string())
            .collect();
        assert_eq!(
            subs,
            [
                "This indicates a bug in by.",
                "If you could open an issue at \
                https://github.com/KotlinIsland/basedpython/issues/new?title=%5Bpanic%5D, \
                we'd be very appreciative!",
            ]
        );
        Ok(())
    }

    /// a pending write cancels the work, and the caller is the one that knows what to do about
    /// that, so it goes back unchanged
    #[test]
    fn a_cancellation_is_handed_back() -> ruff_db::system::Result<()> {
        let project = ProjectMetadata::new("test", SystemPathBuf::from("/"));
        let mut db = TestDb::new(project);
        db.write_file("test.py", "")?;
        let file = system_path_to_file(&db, "test.py").unwrap();

        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            catch_panic(&db, file, PanicActivity::Transpiling, || {
                std::panic::resume_unwind(Box::new(salsa::Cancelled::PendingWrite))
            })
        }));

        let payload = unwound.expect_err("the cancellation unwound past the catch");
        assert!(payload.downcast_ref::<salsa::Cancelled>().is_some());
        Ok(())
    }

    #[test]
    fn check_file_skips_type_checking_when_file_cant_be_read() -> ruff_db::system::Result<()> {
        let project = ProjectMetadata::new("test", SystemPathBuf::from("/"));
        let mut db = TestDb::with_salsa_events(project);
        let path = SystemPath::new("test.py");

        db.write_file(path, "x = 10")?;
        let file = system_path_to_file(&db, path).unwrap();

        // Now the file gets deleted before we had a chance to read its source text.
        db.memory_file_system().remove_file(path)?;
        file.sync(&mut db);

        assert_eq!(source_text(&db, file).as_str(), "");
        assert_eq!(
            check_file_impl(&db, db.program_file(file))
                .as_ref()
                .unwrap_err()
                .headline_message()
                .to_string(),
            "Failed to read file: No such file or directory".to_string()
        );

        let events = db.take_salsa_events();
        assert_function_query_was_not_run(&db, check_types, db.program_file(file), &events);

        // The user now creates a new file with an empty text. The source text
        // content returned by `source_text` remains unchanged, but the diagnostics should get updated.
        db.write_file(path, "").unwrap();

        assert_eq!(source_text(&db, file).as_str(), "");
        assert_eq!(
            check_file_impl(&db, db.program_file(file))
                .as_ref()
                .unwrap()
                .iter()
                .map(|diagnostic| diagnostic.headline_message().to_string())
                .collect::<Vec<_>>(),
            vec![] as Vec<String>
        );

        Ok(())
    }

    /// A diagnostic names its types in the syntax of the file it is reported in, and
    /// that has to hold however the inference behind it was reached. Checking the `.py`
    /// importer first forces the `.by` module's inference, and the message salsa caches
    /// there is the one every later reader of that file sees.
    #[test]
    fn basedpython_diagnostic_keeps_its_spelling_when_a_python_importer_is_checked_first() {
        let root = SystemPathBuf::from("/project");
        let project = ProjectMetadata::new("test", root.clone());
        let mut db = TestDb::new(project);

        db.write_files([
            (
                root.join("lib.by"),
                "def g():\n    c: \"c\" = \"b\"\n    return c\n",
            ),
            (root.join("main.py"), "from lib import g\n\ng()\n"),
        ])
        .unwrap();

        let main = system_path_to_file(&db, root.join("main.py")).unwrap();
        let lib = system_path_to_file(&db, root.join("lib.by")).unwrap();

        // inferring `g`'s return type infers its body, diagnostics and all
        check_file_impl(&db, db.program_file(main)).unwrap();

        let messages: Vec<String> = check_file_impl(&db, db.program_file(lib))
            .unwrap()
            .iter()
            .map(|diagnostic| diagnostic.concise_message().to_string())
            .collect();

        assert_eq!(
            messages,
            vec![r#"Object of type `"b"` is not assignable to `"c"`"#.to_string()]
        );
    }

    #[test]
    fn explicit_file_under_an_excluded_directory() -> ruff_db::system::Result<()> {
        let root = SystemPathBuf::from("/project");
        let path = root.join("dist/keep.py");
        let mut db = TestDb::new(ProjectMetadata::new("test", root.clone()));
        let project = db.project();
        db.write_file(&path, "")?;
        let file = system_path_to_file(&db, &path).unwrap();

        project.set_included_paths(&mut db, vec![path.clone(), root]);
        assert!(project.is_file_included(&db, &path).is_included());
        assert!(project.files(&db).contains(file));

        project.set_force_exclude(&mut db, true);
        project.reload_files(&mut db);
        assert!(!project.is_file_included(&db, &path).is_included());
        assert!(!project.files(&db).contains(file));
        Ok(())
    }

    #[test]
    fn opening_a_dependency_enables_diagnostic_indexing() -> anyhow::Result<()> {
        let metadata = ProjectMetadata::new("test", SystemPathBuf::from("/project"));
        let mut db = TestDb::new(metadata);
        let path = "/deps/library.py";
        db.write_file(path, "if (value := 1):\n    return\n")?;
        let file = system_path_to_file(&db, path)?;
        let module = parsed_module(&db, db.program_file(file).python_file(&db)).load(&db);
        let condition = &module.syntax().body[0].as_if_stmt().unwrap().test;

        let check_index = |db: &TestDb, checked: bool| {
            let index = semantic_index(db, db.program_file(file));
            assert!(
                index
                    .try_definition(db, condition.as_named_expr().unwrap())
                    .is_some()
            );
            assert_eq!(index.is_boolean_test_root(condition), checked);
            assert_eq!(index.semantic_syntax_errors().len(), usize::from(checked));
        };

        let project = db.project();
        check_index(&db, false);
        project.open_file(&mut db, file);
        check_index(&db, true);
        project.close_file(&mut db, file);
        check_index(&db, false);
        Ok(())
    }

    #[test]
    fn explicit_nested_included_file_is_a_literal_match() {
        let root = SystemPathBuf::from("/project");
        let explicit_file = root.join("build/keep.txt");
        let sibling = root.join("other.py");
        let project = ProjectMetadata::new("test", root.clone());
        let mut db = TestDb::new(project);
        let project = db.project();

        project.set_included_paths(&mut db, vec![root, explicit_file.clone()]);
        assert!(project.is_file_included(&db, &sibling).is_included());

        assert_eq!(
            project.is_file_included(&db, &explicit_file),
            IncludeResult::Included {
                literal_match: Some(true)
            }
        );
    }

    #[test]
    fn disabling_indexing_limits_checks_to_open_files_until_reenabled() -> anyhow::Result<()> {
        let system = TestSystem::default();
        let root = SystemPathBuf::from("/project");
        let open_path = root.join("open.py");
        let closed_path = root.join("closed.py");
        system
            .memory_file_system()
            .write_files_all([(&open_path, "missing"), (&closed_path, "missing")])?;
        let metadata = ProjectMetadata::discover(&root, &system)?;
        let mut db = ProjectDatabase::fallible(metadata, system)?;
        let project = db.project();
        let open_file = system_path_to_file(&db, &open_path)?;
        let closed_file = system_path_to_file(&db, &closed_path)?;
        project.open_file(&mut db, open_file);

        let diagnostic_files = |db: &ProjectDatabase| {
            let mut files: Vec<_> = db
                .check()
                .iter()
                .map(|diagnostic| {
                    diagnostic
                        .primary_span()
                        .expect("expected a source diagnostic")
                        .expect_ty_file()
                })
                .collect();
            files.sort_unstable();
            files
        };

        project.set_indexing(&mut db, ProjectIndexing::Disabled);
        assert_eq!(diagnostic_files(&db), [open_file]);

        let mut both_files = [open_file, closed_file];
        both_files.sort_unstable();
        project.set_indexing(&mut db, ProjectIndexing::ProjectRoot);
        assert_eq!(diagnostic_files(&db), both_files);

        Ok(())
    }

    #[test]
    fn configuration_reload_preserves_disabled_indexing() -> anyhow::Result<()> {
        let system = TestSystem::default();
        let root = SystemPathBuf::from("/project");
        system
            .memory_file_system()
            .write_file_all(root.join("main.py"), "value = 1")?;
        let metadata = ProjectMetadata::discover(&root, &system)?;
        let mut db = ProjectDatabase::fallible(metadata, system)?;
        let project = db.project();
        project.set_indexing(&mut db, ProjectIndexing::Disabled);

        let config = root.join("ty.toml");
        db.write_file(&config, "[src]\nexclude = ['ignored.py']")?;
        let change = db.apply_changes(&[ChangeEvent::Created {
            path: config,
            kind: CreatedKind::File,
        }]);

        assert!(change.project_changed());
        assert!(project.files(&db).is_empty());

        Ok(())
    }
}
