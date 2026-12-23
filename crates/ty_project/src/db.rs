use std::fmt::Formatter;
use std::panic::RefUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{cmp, fmt};

pub use self::changes::ChangeResult;
use crate::CollectReporter;
use crate::metadata::pyproject::PyProject;
use crate::metadata::settings::file_settings;
use crate::script::Script;
use crate::uv::UvEnvironments;
use crate::{ProgressReporter, Project, ProjectChecker, ProjectMetadata};
use get_size2::StandardTracker;
use ruff_db::Db as SourceDb;
use ruff_db::diagnostic::Diagnostic;
use ruff_db::files::{File, Files, directory_listing, system_path_to_file};
use ruff_db::source::source_text;
use ruff_db::system::{DbWithWritableSystem, Metadata, System, SystemPath, WritableSystem};
use ruff_db::vendored::VendoredFileSystem;
use ruff_ranged_value::ValueSource;
use salsa::{Database, Event, Setter};
use ty_module_resolver::{BuildInput, pth_files, system_module_search_paths};
use ty_python_core::ProgramFile;
use ty_python_core::program::{
    FallibleStrategy, MisconfigurationStrategy, Program, UseDefaultStrategy,
};
use ty_python_semantic::dependencies::DependencyManifest;
use ty_python_semantic::dependency::DependencyMetadata;
use ty_python_semantic::lint::{LintRegistry, RuleSelection};
use ty_python_semantic::{
    AnalysisSettings, Db as SemanticDb, ExperimentalSettings, PythonVersionWithSource,
    TypeFunctionInterpreter,
};

mod changes;

#[salsa::db]
pub trait Db: SemanticDb {
    fn project(&self) -> Project;

    fn uv_environments(&self) -> &UvEnvironments;

    fn dyn_clone(&self) -> Box<dyn Db>;

    /// The checker for the part of the project that is not Python, if one is
    /// registered. See [`ProjectChecker`].
    fn project_checker(&self) -> Option<&dyn ProjectChecker> {
        None
    }
}

/// Returns the program to use for `file`.
///
/// Scripts use their own program, and project files use the project program. For third-party files,
/// this chooses the most likely program.
fn program_file(db: &dyn Db, file: File) -> ProgramFile<'_> {
    if let Some(script) = Script::for_file(db, file) {
        return script.program(db).program_file(db, file);
    }

    let project = db.project();
    let project_program = project.program(db);
    let Some(path) = file.path(db).as_system_path() else {
        return project_program.program_file(db, file);
    };

    // Even if this file is excluded, `program_for_dependency` prefers the project's
    // search paths over any script's. Skip the glob checks for files under a source root.
    if project_program
        .search_paths(db)
        .first_party_roots()
        .any(|root| path.starts_with(root))
        || project.is_file_included(db, path).is_included()
    {
        return project_program.program_file(db, file);
    }

    program_for_dependency(db, path)
        .unwrap_or(project_program)
        .program_file(db, file)
}

fn program_for_dependency<'db>(db: &'db dyn Db, path: &SystemPath) -> Option<Program<'db>> {
    let project = db.project();
    let project_program = project.program(db);
    if system_module_search_paths(db, project_program.resolver_environment(db))
        .any(|search_path| path.starts_with(search_path))
    {
        return Some(project_program);
    }

    project
        .script_files(db)
        .iter()
        .filter_map(|script| Script::for_file(db, script))
        .map(|script| script.program(db))
        .find(|program| {
            system_module_search_paths(db, program.resolver_environment(db))
                .any(|search_path| path.starts_with(search_path))
        })
}

/// Tracked so that a change to the open-file set only invalidates queries
/// for files whose open state actually changed.
#[salsa::tracked(heap_size=ruff_memory_usage::heap_size, returns(copy))]
fn is_open_file_impl(db: &dyn Db, file: File) -> bool {
    db.project().open_files(db).contains(&file)
}

#[salsa::db]
#[derive(Clone)]
pub struct ProjectDatabase {
    // This handle must remain stable for the lifetime of the database.
    //
    // Many tracked queries branch on the untracked `db.project()` read before
    // consulting tracked `Project` fields. Replacing the handle during reload
    // therefore changes query behavior outside salsa's dependency graph and can
    // trigger stale results.
    //
    // Structural reloads must update the existing `Project` in place via salsa
    // setters instead of swapping in a freshly constructed handle.
    project: Option<Project>,
    /// Shared across snapshots and full walks because the database can reuse cached checks.
    has_completed_full_check: Arc<AtomicBool>,
    files: Arc<Files>,
    uv_environments: UvEnvironments,

    // IMPORTANT: Never return clones of `system` outside `ProjectDatabase` (only return references)
    // or the "trick" to get a mutable `Arc` in `Self::system_mut` is no longer guaranteed to work.
    system: Arc<dyn System + Send + Sync + RefUnwindSafe>,

    // Deliberately not a Salsa input: it is set once before the first check and never
    // changes, so nothing that reads it can go stale, and every handle the parallel
    // check clones keeps it.
    checker: Option<Arc<dyn ProjectChecker>>,

    // IMPORTANT: This field must be the last because we use `trigger_cancellation` (drops all other storage references)
    // to drop all other references to the database, which gives us exclusive access to other `Arc`s stored on this db.
    // However, for this to work it's important that the `storage` is dropped AFTER any `Arc` that
    // we try to mutably borrow using `Arc::get_mut` (like `system`).
    storage: salsa::Storage<ProjectDatabase>,
}

impl ProjectDatabase {
    /// Creates a new database, returning an error if the project metadata is misconfigured.
    pub fn fallible<S>(project_metadata: ProjectMetadata, system: S) -> anyhow::Result<Self>
    where
        S: System + 'static + Send + Sync + RefUnwindSafe,
    {
        Self::new(project_metadata, system, &FallibleStrategy)
    }

    /// Creates a new database, substituting default values for any misconfigured settings.
    pub fn use_defaults<S>(project_metadata: ProjectMetadata, system: S) -> Self
    where
        S: System + 'static + Send + Sync + RefUnwindSafe,
    {
        let Ok(db) = Self::new(project_metadata, system, &UseDefaultStrategy);
        db
    }

    /// Permanently freezes the most heavily read inputs that are immutable during a one-shot check.
    ///
    /// This is intentionally not exhaustive. It includes the program, the most heavily
    /// read immutable [`Project`] inputs, and every field on files created after this call. Existing
    /// files retain their durability. This must not be used by incremental consumers or checks that
    /// apply fixes.
    ///
    /// Initial script synchronization only updates `ScriptEnvironment` inputs, which remain mutable.
    pub fn freeze(&mut self) {
        self.project().freeze(self);
        self.files.freeze();
    }

    /// a database reading what this one reads now, through `system`, with every input frozen:
    /// for a computation that is answered once and never follows an edit, which a frozen
    /// database works out several times faster than one that records what each query read
    ///
    /// it holds this database's project as it is now: its metadata, settings and program
    /// settings, as resolved, and the paths and mode it checks. it indexes the project's files
    /// and reads every file anew through `system`, which must read what this database's system
    /// reads
    ///
    /// `None` where it can't hold what this one holds: where uv gave a script's environment a
    /// result, which only the database it was given to holds
    pub fn frozen_copy<S>(&self, system: S) -> Option<ProjectDatabase>
    where
        S: System + 'static + Send + Sync + RefUnwindSafe,
    {
        if self.uv_environments.any_synchronized(self) {
            return None;
        }
        let project = self.project();
        let mut db = Self {
            project: None,
            storage: salsa::Storage::new(None),
            files: Arc::default(),
            uv_environments: UvEnvironments::default(),
            system: Arc::new(system),
            checker: self.checker.clone(),
            has_completed_full_check: Arc::new(AtomicBool::new(false)),
        };
        let metadata = project.metadata(self).clone();
        metadata.try_add_project_root(&db);
        let copy = Project::from_metadata(
            &db,
            metadata,
            project.settings(self).clone(),
            project.program_settings(self).clone(),
            project.settings_diagnostics(self).to_vec(),
        );
        db.project = Some(copy);
        copy.copy_check_inputs(&mut db, project.check_inputs(self));
        ruff_db::disable_eviction(&mut db);
        db.freeze_open_files();
        db.freeze();
        Some(db)
    }

    /// what a [`Self::frozen_copy`] made now holds besides what it reads through its system,
    /// spelled alike by any process of the same build for copies that hold the same: the
    /// project's metadata, which its settings are resolved from, its program settings as
    /// resolved, and the paths and mode it checks
    pub fn frozen_copy_inputs(&self) -> String {
        let project = self.project();
        format!(
            "metadata {:?}\nprogram {:?}\ncheck {:?}\nchecker {}\n",
            project.metadata(self),
            project.program_settings(self),
            project.check_inputs(self),
            self.checker.is_some(),
        )
    }

    /// Permanently marks the project as never having open files.
    pub fn freeze_open_files(&mut self) {
        let project = self.project();
        project.freeze_open_files(self);
    }

    /// Skips dropping cached Salsa data when the CLI is about to exit. The remaining fields
    /// drop normally so the uv worker pool receives its shutdown signal.
    pub fn forget_storage_on_exit(self) {
        std::mem::forget(self.storage);
    }

    fn new<S, Strategy: MisconfigurationStrategy>(
        project_metadata: ProjectMetadata,
        system: S,
        strategy: &Strategy,
    ) -> Result<Self, Strategy::Error<anyhow::Error>>
    where
        S: System + 'static + Send + Sync + RefUnwindSafe,
    {
        let mut db = Self {
            project: None,
            has_completed_full_check: Arc::new(AtomicBool::new(false)),
            storage: salsa::Storage::new(if tracing::enabled!(tracing::Level::TRACE) {
                Some(Box::new({
                    move |event: Event| {
                        if matches!(event.kind, salsa::EventKind::WillCheckCancellation) {
                            return;
                        }

                        tracing::trace!("Salsa event: {event:?}");
                    }
                }))
            } else {
                None
            }),
            files: Arc::default(),
            uv_environments: UvEnvironments::default(),
            system: Arc::new(system),
            checker: None,
        };

        // TODO: Use the `program_settings` to compute the key for the database's persistent
        //   cache and load the cache if it exists.
        //   we may want to have a dedicated method for this?
        // Important: For persistent caching it's essential that we can compute the
        // cache key before loading the DB. Because of that, access to the `db` (other than system and vendored) is
        // strictly forbidden before resolving the `program_settings`.

        let merged_options = project_metadata.to_merged_options();

        let (program_settings, program_settings_diagnostics) = strategy
            .to_anyhow(merged_options.to_program_settings(db.system(), db.vendored(), strategy))?;

        // This must be called before `from_metadata`, or the `SearchPath` root
        // will take precedence over the `Project` root, resulting in
        // all project files having HIGH durability.
        project_metadata.try_add_project_root(&db);

        let (settings, mut settings_diagnostics) = strategy
            .map_err(merged_options.to_settings(&db, strategy), |error| {
                anyhow::anyhow!("{}", error.pretty(&db))
            })?;
        settings_diagnostics.extend(
            program_settings_diagnostics
                .into_iter()
                .map(|diagnostic| diagnostic.into_diagnostic(&db)),
        );

        db.project = Some(Project::from_metadata(
            &db,
            project_metadata,
            settings,
            program_settings,
            settings_diagnostics,
        ));

        Ok(db)
    }

    /// Checks the files in the project and its dependencies as per the project's check mode.
    ///
    /// Uses current settings and environments without starting or waiting for uv. Returns no
    /// diagnostics for a script while its initial environment synchronization is pending.
    ///
    /// Use [`set_check_mode`] to update the check mode.
    ///
    /// [`set_check_mode`]: ProjectDatabase::set_check_mode
    pub fn check(&self) -> Vec<Diagnostic> {
        let mut collector = CollectReporter::default();
        self.project().check(self, &mut collector);
        collector.into_sorted(self)
    }

    /// Checks the files in the project and its dependencies, using the given reporter.
    ///
    /// Uses the same environment synchronization behavior as [`check`](Self::check).
    ///
    /// Use [`set_check_mode`] to update the check mode.
    ///
    /// [`set_check_mode`]: ProjectDatabase::set_check_mode
    pub fn check_with_reporter(&self, reporter: &mut dyn ProgressReporter) {
        self.project().check(self, reporter);
    }

    pub(super) fn has_completed_full_check(&self) -> bool {
        self.has_completed_full_check.load(Ordering::Relaxed)
    }

    pub(super) fn mark_full_check_completed(&self) {
        self.has_completed_full_check.store(true, Ordering::Relaxed);
    }

    /// Checks `file` using its current settings and available environment.
    /// Reports no diagnostics for a script while its first uv sync is pending.
    ///
    /// Uses the same environment synchronization behavior as [`check`](Self::check).
    #[tracing::instrument(level = "debug", skip(self))]
    pub fn check_file(&self, file: File) -> Vec<Diagnostic> {
        crate::check_file(self, file)
    }

    /// Registers the checker for the part of the project that is not Python.
    ///
    /// Must be called before the first check: it is not a Salsa input, so a checker
    /// registered later does not invalidate anything already computed.
    pub fn set_checker(&mut self, checker: Arc<dyn ProjectChecker>) {
        self.checker = Some(checker);
    }

    /// The set of files this database checks.
    pub fn check_mode(&self) -> CheckMode {
        self.project().check_mode(self)
    }

    /// Returns a program whose configured search paths contain `path`.
    ///
    /// Prefers the project environment, then existing script environments. This does not require
    /// the file to exist or to have been imported, and does not synchronize environments.
    pub fn program_for_dependency(&self, path: &SystemPath) -> Option<Program<'_>> {
        program_for_dependency(self, path)
    }

    /// Set the check mode for the project.
    pub fn set_check_mode(&mut self, mode: CheckMode) {
        if self.project().check_mode(self) != mode {
            tracing::debug!("Updating project to check {mode}");
            self.project().set_check_mode(self).to(mode);
        }
    }

    /// Returns a mutable reference to the system.
    ///
    /// WARNING: Triggers a new revision, canceling other database handles. This can lead to deadlock.
    pub fn system_mut(&mut self) -> &mut dyn System {
        self.trigger_cancellation();

        Arc::get_mut(&mut self.system).expect(
            "ref count should be 1 because `trigger_cancellation` drops all other DB references.",
        )
    }

    /// Returns a [`SalsaMemoryDump`] that can be used to dump Salsa memory usage information
    /// to the CLI after a typechecker run.
    ///
    /// Triggers cancellation and waits for all other database handles to be dropped.
    /// This can deadlock if the current thread owns another handle.
    pub fn salsa_memory_dump(&mut self) -> SalsaMemoryDump {
        let memory_usage = ruff_memory_usage::attach_tracker(StandardTracker::new(), || {
            <dyn salsa::Database>::memory_usage(self)
        });

        let mut ingredients = memory_usage
            .structs
            .into_iter()
            .filter(|ingredient| ingredient.count() > 0)
            .collect::<Vec<_>>();
        let mut memos = memory_usage
            .queries
            .into_iter()
            .filter(|(_, memos)| memos.count() > 0)
            .collect::<Vec<_>>();

        ingredients.sort_by_key(|ingredient| {
            let heap_size = ingredient.heap_size_of_fields().unwrap_or_else(|| {
                // Salsa currently does not expose a way to track the heap size of interned
                // query arguments.
                if !ingredient.debug_name().contains("interned_arguments") {
                    tracing::warn!(
                        "expected `heap_size` to be provided by Salsa struct `{}`",
                        ingredient.debug_name()
                    );
                }

                0
            });

            cmp::Reverse(ingredient.size_of_fields() + heap_size)
        });

        memos.sort_by_key(|(query, memo)| {
            let heap_size = memo.heap_size_of_fields().unwrap_or_else(|| {
                tracing::warn!("expected `heap_size` to be provided by Salsa query `{query}`");
                0
            });

            cmp::Reverse(memo.size_of_fields() + heap_size)
        });

        let mut total_fields = 0;
        let mut total_metadata = 0;
        for ingredient in &ingredients {
            total_fields += ingredient.size_of_fields();
            total_fields += ingredient.heap_size_of_fields().unwrap_or(0);
            total_metadata += ingredient.size_of_metadata();
        }

        let mut total_memo_fields = 0;
        let mut total_memo_metadata = 0;
        for (_, memo) in &memos {
            total_memo_fields += memo.size_of_fields();
            total_memo_fields += memo.heap_size_of_fields().unwrap_or(0);
            total_memo_metadata += memo.size_of_metadata();
        }

        SalsaMemoryDump {
            total_fields,
            total_metadata,
            total_memo_fields,
            total_memo_metadata,
            ingredients,
            memos,
        }
    }
}

impl std::fmt::Debug for ProjectDatabase {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProjectDatabase")
            .field("project", &self.project)
            .field("files", &self.files)
            .field("system", &self.system)
            .finish_non_exhaustive()
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize)]
#[cfg_attr(test, derive(serde::Serialize))]
pub enum CheckMode {
    /// Checks the open files in the project.
    OpenFiles,

    /// Checks all files in the project, ignoring the open file set.
    ///
    /// This includes virtual files, such as those opened in an editor.
    #[default]
    AllFiles,
}

impl fmt::Display for CheckMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CheckMode::OpenFiles => write!(f, "open files"),
            CheckMode::AllFiles => write!(f, "all files"),
        }
    }
}

/// Stores memory usage information.
pub struct SalsaMemoryDump {
    total_fields: usize,
    total_metadata: usize,
    total_memo_fields: usize,
    total_memo_metadata: usize,
    ingredients: Vec<salsa::IngredientInfo>,
    memos: Vec<(&'static str, salsa::IngredientInfo)>,
}

#[expect(clippy::cast_precision_loss)]
fn bytes_to_mb(total: usize) -> f64 {
    total as f64 / 1_000_000.
}

impl SalsaMemoryDump {
    /// Returns a short report that provides total memory usage information.
    pub fn display_short(self) -> impl fmt::Display {
        std::fmt::from_fn(move |f| {
            let SalsaMemoryDump {
                total_fields,
                total_metadata,
                total_memo_fields,
                total_memo_metadata,
                ref ingredients,
                ref memos,
            } = self;

            writeln!(f, "=======SALSA SUMMARY=======")?;

            writeln!(
                f,
                "TOTAL MEMORY USAGE: {:.2}MB",
                bytes_to_mb(
                    total_metadata + total_fields + total_memo_fields + total_memo_metadata
                )
            )?;

            writeln!(
                f,
                "    struct metadata = {:.2}MB",
                bytes_to_mb(total_metadata),
            )?;
            writeln!(f, "    struct fields = {:.2}MB", bytes_to_mb(total_fields))?;
            writeln!(
                f,
                "    memo metadata = {:.2}MB",
                bytes_to_mb(total_memo_metadata),
            )?;
            writeln!(
                f,
                "    memo fields = {:.2}MB",
                bytes_to_mb(total_memo_fields),
            )?;

            writeln!(f, "QUERY COUNT: {}", memos.len())?;
            writeln!(f, "STRUCT COUNT: {}", ingredients.len())?;

            Ok(())
        })
    }

    /// Returns a short report that provides fine-grained memory usage information per
    /// Salsa ingredient.
    pub fn display_full(self) -> impl fmt::Display {
        std::fmt::from_fn(move |f| {
            let SalsaMemoryDump {
                total_fields,
                total_metadata,
                total_memo_fields,
                total_memo_metadata,
                ref ingredients,
                ref memos,
            } = self;

            writeln!(f, "=======SALSA STRUCTS=======")?;

            for ingredient in ingredients {
                let size_of_fields =
                    ingredient.size_of_fields() + ingredient.heap_size_of_fields().unwrap_or(0);

                writeln!(
                    f,
                    "{:<50} metadata={:<8} fields={:<8} count={}",
                    format!("`{}`", ingredient.debug_name()),
                    format!("{:.2}MB", bytes_to_mb(ingredient.size_of_metadata())),
                    format!("{:.2}MB", bytes_to_mb(size_of_fields)),
                    ingredient.count()
                )?;
            }

            writeln!(f, "=======SALSA QUERIES=======")?;

            for (query_fn, memo) in memos {
                let size_of_fields =
                    memo.size_of_fields() + memo.heap_size_of_fields().unwrap_or(0);

                writeln!(f, "`{query_fn} -> {}`", memo.debug_name())?;

                writeln!(
                    f,
                    "    metadata={:<8} fields={:<8} count={}",
                    format!("{:.2}MB", bytes_to_mb(memo.size_of_metadata())),
                    format!("{:.2}MB", bytes_to_mb(size_of_fields)),
                    memo.count()
                )?;
            }

            writeln!(f, "=======SALSA SUMMARY=======")?;
            writeln!(
                f,
                "TOTAL MEMORY USAGE: {:.2}MB",
                bytes_to_mb(
                    total_metadata + total_fields + total_memo_fields + total_memo_metadata
                )
            )?;

            writeln!(
                f,
                "    struct metadata = {:.2}MB",
                bytes_to_mb(total_metadata),
            )?;
            writeln!(f, "    struct fields = {:.2}MB", bytes_to_mb(total_fields))?;
            writeln!(
                f,
                "    memo metadata = {:.2}MB",
                bytes_to_mb(total_memo_metadata),
            )?;
            writeln!(
                f,
                "    memo fields = {:.2}MB",
                bytes_to_mb(total_memo_fields),
            )?;

            Ok(())
        })
    }

    /// Serializes the memory dump to JSON.
    pub fn to_json(&self) -> String {
        #[derive(serde::Serialize)]
        struct MemoryReport {
            total_bytes: usize,
            struct_metadata_bytes: usize,
            struct_fields_bytes: usize,
            memo_metadata_bytes: usize,
            memo_fields_bytes: usize,
            structs: Vec<IngredientReport>,
            queries: Vec<QueryReport>,
        }

        #[derive(serde::Serialize)]
        struct IngredientReport {
            name: String,
            metadata_bytes: usize,
            fields_bytes: usize,
            count: usize,
        }

        #[derive(serde::Serialize)]
        struct QueryReport {
            name: String,
            return_type: String,
            metadata_bytes: usize,
            fields_bytes: usize,
            count: usize,
        }

        let structs = self
            .ingredients
            .iter()
            .map(|ingredient| IngredientReport {
                name: ingredient.debug_name().to_string(),
                metadata_bytes: ingredient.size_of_metadata(),
                fields_bytes: ingredient.size_of_fields()
                    + ingredient.heap_size_of_fields().unwrap_or(0),
                count: ingredient.count(),
            })
            .collect();

        let queries = self
            .memos
            .iter()
            .map(|(query_fn, memo)| QueryReport {
                name: (*query_fn).to_string(),
                return_type: memo.debug_name().to_string(),
                metadata_bytes: memo.size_of_metadata(),
                fields_bytes: memo.size_of_fields() + memo.heap_size_of_fields().unwrap_or(0),
                count: memo.count(),
            })
            .collect();

        let report = MemoryReport {
            total_bytes: self.total_fields
                + self.total_metadata
                + self.total_memo_fields
                + self.total_memo_metadata,
            struct_metadata_bytes: self.total_metadata,
            struct_fields_bytes: self.total_fields,
            memo_metadata_bytes: self.total_memo_metadata,
            memo_fields_bytes: self.total_memo_fields,
            structs,
            queries,
        };

        serde_json::to_string_pretty(&report).expect("Failed to serialize memory report")
    }
}

#[salsa::db]
impl ty_module_resolver::Db for ProjectDatabase {
    fn hides_source(&self, path: &SystemPath) -> bool {
        self.project.is_some_and(|project| {
            crate::build_output::hidden_by_an_ignore_file(self, project, path)
        })
    }
}

#[salsa::db]
impl SemanticDb for ProjectDatabase {
    fn check_file(&self, file: File) -> Vec<Diagnostic> {
        ProjectDatabase::check_file(self, file)
    }

    fn program_file(&self, file: File) -> ProgramFile<'_> {
        program_file(self, file)
    }

    fn python_version_with_source(&self, file: File) -> &PythonVersionWithSource {
        match Script::for_file(self, file) {
            None => &self.project().program_settings(self).python_version,
            Some(script) => script.python_version_with_source(self),
        }
    }

    fn rule_selection(&self, file: File) -> &RuleSelection {
        let settings = file_settings(self, file);
        settings.rules(self)
    }

    fn lint_registry(&self) -> &LintRegistry {
        ty_python_semantic::default_lint_registry()
    }

    fn analysis_settings(&self, file: File) -> &AnalysisSettings {
        let settings = file_settings(self, file);
        settings.analysis(self)
    }

    fn experimental_settings(&self) -> &ExperimentalSettings {
        self.project().settings(self).experimental()
    }

    fn dependency_metadata(&self, file: File) -> Option<&DependencyMetadata> {
        if let Some(script) = Script::for_file(self, file) {
            return script.dependency_metadata(self).as_ref().ok()?.as_deref();
        }

        self.project()
            .dependency_metadata(self)
            .as_ref()
            .ok()?
            .as_deref()
    }

    fn verbose(&self) -> bool {
        self.project().verbose(self)
    }

    fn is_open_file(&self, file: File) -> bool {
        is_open_file_impl(self, file)
    }

    fn django_settings_file(&self) -> Option<File> {
        self.project_checker()?.django_settings_file(self)
    }

    fn project_declares_conformances(&self) -> bool {
        *project_declares_conformances(self, self.project())
    }

    fn project_files(&self) -> Option<&[File]> {
        Some(project_file_list(self, self.project?))
    }

    fn type_function_interpreter(&self) -> Result<TypeFunctionInterpreter, String> {
        self.project
            .and_then(|project| project_interpreter(self, project).clone())
            .unwrap_or_else(|| Ok(TypeFunctionInterpreter::on_path()))
    }

    fn is_excluded_directory(&self, path: &SystemPath) -> bool {
        self.project
            .is_some_and(|project| !project.settings(self).src().is_directory_included(path))
    }

    fn dependency_manifest(&self, file: File) -> Option<&DependencyManifest> {
        // a script carries its own requirements and is not covered by the
        // project's
        script_dependency_manifest(self, file)
            .as_ref()
            .or_else(|| project_dependency_manifest(self, self.project()).as_ref())
    }

    fn dyn_clone(&self) -> Box<dyn SemanticDb> {
        Box::new(self.clone())
    }
}

#[salsa::db]
impl ty_python_core::Db for ProjectDatabase {
    fn should_check_file(&self, file: File) -> bool {
        self.project
            .is_some_and(|_| crate::should_check_file(self, file))
    }

    fn is_project_source(&self, file: File) -> bool {
        self.project
            .is_none_or(|project| project.is_source_file(self, file))
    }

    fn project_source_files(&self) -> Vec<File> {
        self.project.map_or_else(Vec::new, |project| {
            (&project.source_files(self)).into_iter().collect()
        })
    }

    fn project_root(&self) -> Option<&SystemPath> {
        self.project.map(|project| project.root(self))
    }

    fn leaves_out_of_build(&self, path: &SystemPath, input: BuildInput) -> bool {
        self.project
            .is_some_and(|project| crate::build_output::leaves_out(self, project, path, input))
    }

    fn project_distribution(&self) -> Option<String> {
        // a wheel is packaged only of a project whose `pyproject.toml` names it
        self.project
            .map(|project| project.metadata(self).name().to_owned())
    }

    fn packaged_as_wheel(&self) -> bool {
        self.project.is_some_and(|project| {
            project.metadata(self).build_backend() == Some(crate::BASEDPYTHON_BUILD_BACKEND)
        })
    }

    fn block_scoped_declarations(&self, file: File) -> bool {
        file_settings(self, file)
            .analysis(self)
            .block_scoped_declarations
    }

    fn python_exception_tracking(&self, file: File) -> bool {
        // a dependency's python is read like a stub: a call into it raises nothing as far as
        // the analysis is concerned. following it would infer every body a project's calls
        // reach into, for sets that its own clauses never bound
        self.is_project_source(file)
            && file_settings(self, file)
                .analysis(self)
                .python_exception_tracking
    }
}

#[salsa::db]
impl SourceDb for ProjectDatabase {
    fn vendored(&self) -> &VendoredFileSystem {
        ty_vendored::file_system()
    }

    fn system(&self) -> &dyn System {
        &*self.system
    }

    fn files(&self) -> &Files {
        &self.files
    }
}

#[salsa::db]
impl salsa::Database for ProjectDatabase {}

impl DbWithWritableSystem for ProjectDatabase {
    fn writable_system(&self) -> ruff_db::system::Result<&dyn WritableSystem> {
        self.system().as_writable().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "The system does not support writing files",
            )
        })
    }
}

#[salsa::db]
impl Db for ProjectDatabase {
    fn project(&self) -> Project {
        self.project.unwrap()
    }

    fn uv_environments(&self) -> &UvEnvironments {
        &self.uv_environments
    }

    fn dyn_clone(&self) -> Box<dyn Db> {
        Box::new(self.clone())
    }

    fn project_checker(&self) -> Option<&dyn ProjectChecker> {
        self.checker.as_deref()
    }
}

#[cfg(feature = "format")]
mod format {
    use crate::ProjectDatabase;
    use ruff_db::files::File;
    use ruff_python_formatter::{Db as FormatDb, PyFormatOptions};
    use ty_python_semantic::Db as _;

    #[salsa::db]
    impl FormatDb for ProjectDatabase {
        fn format_options(&self, file: File) -> PyFormatOptions {
            let source_ty = file.source_type(self);
            PyFormatOptions::from_source_type(source_ty)
                .with_target_version(self.program_file(file).python_version(self))
        }
    }
}

#[cfg(any(test, feature = "testing"))]
#[cfg_attr(not(feature = "testing"), expect(unreachable_pub))]
pub(crate) mod testing {
    use std::sync::{Arc, Mutex};

    use ruff_db::Db as SourceDb;
    use ruff_db::diagnostic::Diagnostic;
    use ruff_db::files::{File, FileRootKind, Files};
    use ruff_db::system::{DbWithTestSystem, System, SystemPath, SystemPathBuf, TestSystem};
    use ruff_db::vendored::VendoredFileSystem;
    #[cfg(any(test, feature = "testing"))]
    use ruff_python_ast::PythonVersion;
    use ty_module_resolver::SearchPathSettings;
    use ty_python_core::ProgramFile;
    use ty_python_core::program::Program;
    use ty_python_core::program::{FallibleStrategy, ProgramSettings};
    #[cfg(any(test, feature = "testing"))]
    use ty_python_semantic::ProgramEnvironment;
    use ty_python_semantic::dependencies::DependencyManifest;
    use ty_python_semantic::dependency::DependencyMetadata;
    use ty_python_semantic::lint::{LintRegistry, RuleSelection};
    use ty_python_semantic::{
        AnalysisSettings, ExperimentalSettings, PythonVersionWithSource, django_settings,
    };

    use crate::db::Db;
    use crate::metadata::settings::file_settings;
    use crate::script::Script;
    use crate::uv::UvEnvironments;
    use crate::{Project, ProjectMetadata};

    type Events = Arc<Mutex<Vec<salsa::Event>>>;

    #[salsa::db]
    #[derive(Clone)]
    pub struct TestDb {
        storage: salsa::Storage<Self>,
        /// `None` for a database built by [`Self::new`], which records nothing
        #[cfg(any(test, feature = "testing"))]
        events: Option<Events>,
        files: Arc<Files>,
        uv_environments: UvEnvironments,
        system: TestSystem,
        vendored: VendoredFileSystem,
        project: Option<Project>,
        /// whether the settings module the project's `manage.py` names is read, as the django
        /// checker an editor or `by check` registers reads it
        reads_django_settings: bool,
    }

    impl TestDb {
        /// A database that does not record salsa events.
        ///
        /// The transpiler builds one of these per file it converts, so this is not
        /// only a test fixture. Recording every salsa event costs a mutex and a push
        /// per event and retains them all in an unbounded `Vec`, which is a large
        /// price for something only `with_salsa_events`'s callers read.
        /// Worse, it turns a query that fails to converge into an out-of-memory kill
        /// rather than a slow one, which hides what actually went wrong.
        pub fn new(project: ProjectMetadata) -> Self {
            Self::build(project, false)
        }

        /// A database that records every salsa event, for tests that assert on which
        /// queries ran. Read the events back with [`Self::take_salsa_events`].
        ///
        /// A crate above this one asserts on the event stream through the `testing` feature:
        /// `ty_ide` checks that an edit leaves the queries of unrelated modules unrun.
        #[cfg(any(test, feature = "testing"))]
        pub fn with_salsa_events(project: ProjectMetadata) -> Self {
            Self::build(project, true)
        }

        fn build(project: ProjectMetadata, record_events: bool) -> Self {
            let events = record_events.then(Events::default);
            let mut db = Self {
                storage: salsa::Storage::new(events.as_ref().map(|events| {
                    let events = events.clone();
                    Box::new(move |event| {
                        let mut events = events.lock().unwrap();
                        events.push(event);
                    }) as _
                })),
                system: TestSystem::default(),
                vendored: ty_vendored::file_system().clone(),
                files: Arc::default(),
                uv_environments: UvEnvironments::default(),
                #[cfg(any(test, feature = "testing"))]
                events,
                project: None,
                reads_django_settings: false,
            };

            let (settings, settings_diagnostics) = project
                .to_merged_options()
                .to_settings(&db, &FallibleStrategy)
                .unwrap();
            let root = project.root().to_path_buf();
            db.system
                .memory_file_system()
                .create_directory_all(&root)
                .expect("create project root");
            let search_paths = SearchPathSettings::new(vec![root.clone()])
                .to_search_paths(db.system(), db.vendored(), &FallibleStrategy)
                .expect("Valid search path settings");

            db.files().try_add_root(&db, &root, FileRootKind::Project);

            let mut program_settings = ProgramSettings::empty(db.vendored());
            program_settings.search_paths = search_paths;
            let project = Project::from_metadata(
                &db,
                project,
                settings,
                program_settings,
                settings_diagnostics,
            );
            db.project = Some(project);
            db
        }

        /// read the settings module the project names, as the django checker does
        pub fn read_django_settings(&mut self) {
            self.reads_django_settings = true;
        }

        pub fn init_program(&mut self) -> anyhow::Result<()> {
            self.init_program_with_python_version(PythonVersion::latest_ty())
        }

        pub fn init_program_with_python_version(
            &mut self,
            python_version: PythonVersion,
        ) -> anyhow::Result<()> {
            self.init_program_inner(python_version, Vec::new());
            Ok(())
        }

        /// Like [`init_program`](Self::init_program), but also resolving each
        /// given directory as a site-packages (third-party) search path.
        /// Write the mock package files *before* calling this — search paths
        /// are validated eagerly.
        pub fn init_program_with_site_packages(
            &mut self,
            site_packages: impl IntoIterator<Item = impl AsRef<SystemPath>>,
        ) -> anyhow::Result<()> {
            self.init_program_inner(
                PythonVersion::latest_ty(),
                site_packages
                    .into_iter()
                    .map(|path| path.as_ref().to_path_buf())
                    .collect(),
            );
            Ok(())
        }

        fn init_program_inner(
            &mut self,
            python_version: PythonVersion,
            site_packages_paths: Vec<SystemPathBuf>,
        ) {
            let root = self.project().root(self);

            let search_paths = SearchPathSettings {
                site_packages_paths,
                ..SearchPathSettings::new(vec![root.to_path_buf()])
            }
            .to_search_paths(self.system(), self.vendored(), &FallibleStrategy)
            .expect("Valid search path settings");

            self.files().try_add_root(self, root, FileRootKind::Project);

            let mut settings = ProgramSettings::empty(self.vendored());
            settings.python_version = PythonVersionWithSource {
                source: ty_python_semantic::PythonVersionSource::Default,
                version: python_version,
            };
            settings.search_paths = search_paths;
            // the project has to carry these too: `Project::program` rebuilds the program
            // from the project's own settings, so a query that asks the project rather
            // than a file would otherwise see no site-packages at all
            Program::from_settings(self, &settings);
            self.project().update_program(self, settings);
        }

        #[cfg(feature = "testing")]
        pub fn set_python_version(&mut self, python_version: PythonVersion) {
            let project = self.project();
            let mut settings = project.program_settings(self).clone();
            settings.python_version = PythonVersionWithSource {
                source: ty_python_semantic::PythonVersionSource::Default,
                version: python_version,
            };
            project.update_program(self, settings);
        }
    }

    impl TestDb {
        #[cfg(feature = "testing")]
        pub fn program_environment(&self) -> ProgramEnvironment<'_> {
            ProgramEnvironment::from_program(self.project().program(self))
        }

        /// Takes the salsa events.
        ///
        /// Only a database built by [`Self::with_salsa_events`] has any to take. Reading
        /// them back from one built by [`Self::new`] would hand an assertion that a query
        /// did not run an empty list, which it passes whatever ran.
        #[cfg(any(test, feature = "testing"))]
        pub fn take_salsa_events(&mut self) -> Vec<salsa::Event> {
            let events = self
                .events
                .as_ref()
                .expect("a database built by `TestDb::with_salsa_events` records events");
            let mut events = events.lock().unwrap();

            std::mem::take(&mut *events)
        }
    }

    impl DbWithTestSystem for TestDb {
        fn test_system(&self) -> &TestSystem {
            &self.system
        }

        fn test_system_mut(&mut self) -> &mut TestSystem {
            &mut self.system
        }
    }

    #[salsa::db]
    impl SourceDb for TestDb {
        fn vendored(&self) -> &VendoredFileSystem {
            &self.vendored
        }

        fn system(&self) -> &dyn System {
            &self.system
        }

        fn files(&self) -> &Files {
            &self.files
        }
    }

    #[salsa::db]
    impl ty_module_resolver::Db for TestDb {}

    #[salsa::db]
    impl ty_python_core::Db for TestDb {
        fn should_check_file(&self, file: ruff_db::files::File) -> bool {
            crate::should_check_file(self, file)
        }

        fn project_source_files(&self) -> Vec<ruff_db::files::File> {
            (&self.project().source_files(self)).into_iter().collect()
        }

        fn block_scoped_declarations(&self, _file: ruff_db::files::File) -> bool {
            self.project()
                .settings(self)
                .analysis()
                .block_scoped_declarations
        }

        fn python_exception_tracking(&self, _file: ruff_db::files::File) -> bool {
            self.project()
                .settings(self)
                .analysis()
                .python_exception_tracking
        }
    }

    #[salsa::db]
    impl ty_python_semantic::Db for TestDb {
        fn program_file(&self, file: File) -> ProgramFile<'_> {
            super::program_file(self, file)
        }

        fn python_version_with_source(&self, file: File) -> &PythonVersionWithSource {
            match Script::for_file(self, file) {
                None => &self.project().program_settings(self).python_version,
                Some(script) => script.python_version_with_source(self),
            }
        }

        #[inline]
        fn check_file(&self, file: File) -> Vec<Diagnostic> {
            crate::check_file(self, file)
        }

        fn rule_selection(&self, file: ruff_db::files::File) -> &RuleSelection {
            file_settings(self, file).rules(self)
        }

        fn lint_registry(&self) -> &LintRegistry {
            ty_python_semantic::default_lint_registry()
        }

        fn analysis_settings(&self, file: ruff_db::files::File) -> &AnalysisSettings {
            file_settings(self, file).analysis(self)
        }

        fn dependency_metadata(&self, file: File) -> Option<&DependencyMetadata> {
            if let Some(script) = Script::for_file(self, file) {
                return script.dependency_metadata(self).as_ref().ok()?.as_deref();
            }

            self.project()
                .dependency_metadata(self)
                .as_ref()
                .ok()?
                .as_deref()
        }

        fn experimental_settings(&self) -> &ExperimentalSettings {
            self.project().settings(self).experimental()
        }

        fn verbose(&self) -> bool {
            false
        }

        fn is_open_file(&self, file: File) -> bool {
            super::is_open_file_impl(self, file)
        }

        fn project_declares_conformances(&self) -> bool {
            *super::project_declares_conformances(self, self.project())
        }

        fn project_files(&self) -> Option<&[File]> {
            Some(super::project_file_list(self, self.project()))
        }

        fn is_excluded_directory(&self, path: &SystemPath) -> bool {
            !self
                .project()
                .settings(self)
                .src()
                .is_directory_included(path)
        }

        fn django_settings_file(&self) -> Option<File> {
            if !self.reads_django_settings {
                return None;
            }
            let namings = django_settings::settings_namings(
                self,
                super::project_file_list(self, self.project())
                    .iter()
                    .copied(),
            );
            django_settings::settings_file(self, &namings)
        }

        fn dependency_manifest(&self, file: File) -> Option<&DependencyManifest> {
            super::script_dependency_manifest(self, file)
                .as_ref()
                .or_else(|| super::project_dependency_manifest(self, self.project()).as_ref())
        }

        fn dyn_clone(&self) -> Box<dyn ty_python_semantic::Db> {
            Box::new(self.clone())
        }
    }

    #[salsa::db]
    impl Db for TestDb {
        fn project(&self) -> Project {
            self.project.unwrap()
        }

        fn uv_environments(&self) -> &UvEnvironments {
            &self.uv_environments
        }

        fn dyn_clone(&self) -> Box<dyn Db> {
            Box::new(self.clone())
        }
    }

    #[salsa::db]
    impl salsa::Database for TestDb {}
}

#[cfg(test)]
mod tests {
    use ruff_db::Db as _;
    use ruff_db::files::{File, FilePath, FileRootKind, system_path_to_file};
    use ruff_db::system::{DbWithWritableSystem as _, MemoryFileSystem, SystemPathBuf, TestSystem};
    use ruff_db::testing::assert_function_query_was_not_run_by_name;
    use ruff_python_trivia::textwrap::dedent;
    use salsa::plumbing::current_revision;
    use ty_module_resolver::list_modules;
    use ty_python_semantic::Db as _;

    use crate::db::testing::TestDb;
    use crate::watch::{ChangeEvent, CreatedKind, DeletedKind};
    use crate::{Db, ProjectDatabase, ProjectMetadata};

    #[test]
    fn checks_use_available_script_environment_without_running_uv() -> anyhow::Result<()> {
        let system = TestSystem::default();
        let root = SystemPathBuf::from("/project");
        system.memory_file_system().write_file_all(
            root.join("script.py"),
            dedent(
                r"
                # /// script
                # dependencies = []
                #
                # [tool.ty]
                # project-manager.script = 'uv'
                # ///

                import nonexistent_script_dependency
                ",
            )
            .as_ref(),
        )?;
        let metadata = ProjectMetadata::discover(&root, &system)?;
        let db = ProjectDatabase::fallible(metadata, system)?;
        let file = system_path_to_file(&db, root.join("script.py"))?;

        // This system cannot run commands. Analysis still reports the missing import using its
        // available configuration; preparing the environment is the host's responsibility.
        let diagnostics = db.check();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].id().as_str(), "import-not-found");
        let diagnostics = db.check_file(file);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].id().as_str(), "import-not-found");

        Ok(())
    }

    #[test]
    fn unrelated_file_change_does_not_advance_revision() -> anyhow::Result<()> {
        let system = TestSystem::default();
        let fs = system.memory_file_system().clone();
        fs.write_files_all([
            ("/project/main.py", ""),
            ("/project/unrelated.log", "before"),
        ])?;
        let metadata = ProjectMetadata::new("test", SystemPathBuf::from("/project"));
        let mut db = ProjectDatabase::fallible(metadata, system)?;
        db.project().files(&db);
        let revision = current_revision(&db);

        fs.write_file_all("/project/unrelated.log", "after")?;
        db.apply_changes(&[ChangeEvent::file_content_changed(SystemPathBuf::from(
            "/project/unrelated.log",
        ))]);

        assert_eq!(current_revision(&db), revision);

        Ok(())
    }

    #[test]
    fn force_exclude_respects_globs_for_recreated_files() -> anyhow::Result<()> {
        let system = TestSystem::default();
        let fs = system.memory_file_system().clone();
        let root = SystemPathBuf::from("/project");
        let path = root.join("tool");
        fs.write_file_all(root.join("ty.toml"), "[src]\nexclude = ['tool*']\n")?;
        fs.write_file_all(&path, "")?;
        let metadata = ProjectMetadata::discover(&root, &system)?;
        let mut db = ProjectDatabase::fallible(metadata, system)?;
        let project = db.project();
        project.set_included_paths(&mut db, vec![path.clone()]);
        project.set_force_exclude(&mut db, true);
        assert!(project.files(&db).is_empty());

        fs.remove_file(&path)?;
        fs.write_file_all(&path, "")?;
        db.apply_changes(&[ChangeEvent::Created {
            path,
            kind: CreatedKind::File,
        }]);
        assert!(project.files(&db).is_empty());

        Ok(())
    }

    #[test]
    fn force_exclude_tracks_edits_to_explicit_extensionless_scripts() -> anyhow::Result<()> {
        let system = TestSystem::default();
        let fs = system.memory_file_system().clone();
        let root = SystemPathBuf::from("/project");
        let path = root.join("script");
        fs.write_file_all(root.join("ty.toml"), "[src]\nexclude-scripts = true\n")?;
        fs.write_file_all(&path, "")?;
        let metadata = ProjectMetadata::discover(&root, &system)?;
        let mut db = ProjectDatabase::fallible(metadata, system)?;
        let project = db.project();
        project.set_included_paths(&mut db, vec![path.clone()]);
        project.set_force_exclude(&mut db, true);
        let file = system_path_to_file(&db, &path)?;
        assert!(project.files(&db).contains(file));

        fs.write_file_all(&path, "# /// script\n# dependencies = []\n# ///\n")?;
        db.apply_changes(&[ChangeEvent::file_content_changed(path.clone())]);
        assert!(!project.files(&db).contains(file));

        fs.write_file_all(&path, "")?;
        db.apply_changes(&[ChangeEvent::file_content_changed(path)]);
        assert!(project.files(&db).contains(file));

        Ok(())
    }

    #[test]
    fn changed_script_metadata_updates_import_resolution() -> anyhow::Result<()> {
        let system = TestSystem::default();
        let fs = system.memory_file_system().clone();
        let root = SystemPathBuf::from("/project");
        let script = root.join("script.py");
        let ordinary = "import dependency";
        fs.write_files_all([
            (script.clone(), ordinary),
            (SystemPathBuf::from("/external/dependency.py"), ""),
        ])?;
        let metadata = ProjectMetadata::discover(&root, &system)?;
        let mut db = ProjectDatabase::fallible(metadata, system)?;
        assert_eq!(db.check().len(), 1);

        fs.write_file_all(
            &script,
            dedent(
                r"
                # /// script
                # [tool.ty.environment]
                # extra-paths = ['../external']
                # [tool.ty.rules]
                # shadowed-first-party-module = 'ignore'
                # ///
                import dependency
                ",
            )
            .as_ref(),
        )?;
        db.apply_changes(&[ChangeEvent::file_content_changed(script.clone())]);
        assert!(db.check().is_empty());

        fs.write_file_all(&script, ordinary)?;
        db.apply_changes(&[ChangeEvent::file_content_changed(script)]);
        assert_eq!(db.check().len(), 1);

        Ok(())
    }

    // Without uv metadata or an enabled dependency rule, checking settings and imports
    // should not query dependency metadata.
    #[test]
    fn dependency_metadata_isnt_queried_unnecessarily() -> anyhow::Result<()> {
        let root = SystemPathBuf::from("/project");
        let mut db = TestDb::with_salsa_events(ProjectMetadata::new("app", root.clone()));
        db.write_file(
            root.join("main.py"),
            "import typing\nfrom typing import Any\n",
        )?;
        let file = system_path_to_file(&db, root.join("main.py"))?;

        assert!(db.project().check_settings(&db).is_empty());
        assert!(db.check_file(file).is_empty());
        let events = db.take_salsa_events();
        for query in ["missing_direct_dependency", "Project::dependency_metadata_"] {
            assert_function_query_was_not_run_by_name(&db, query, None, &events);
        }

        Ok(())
    }

    #[test]
    fn frozen_inputs_support_a_one_shot_check() -> anyhow::Result<()> {
        let system = TestSystem::default();
        let project = SystemPathBuf::from("/project");
        system
            .memory_file_system()
            .write_file_all(project.join("main.py"), "x: int = 'not an int'")?;

        let metadata = ProjectMetadata::discover(&project, &system)?;
        let mut db = ProjectDatabase::fallible(metadata, system)?;
        db.freeze();

        assert_eq!(db.check().len(), 1);

        Ok(())
    }

    #[test]
    fn search_root_registration() -> anyhow::Result<()> {
        let system = TestSystem::default();
        let project = SystemPathBuf::from("/project");
        let project_src = project.join("src");
        let external = SystemPathBuf::from("/external");
        let venv = project.join(".venv");

        system.memory_file_system().write_files_all([
            (
                project.join("ty.toml"),
                r#"
                [environment]
                root = ["src", "../external"]
                extra-paths = [".venv"]
                "#,
            ),
            (project_src.join("foo.py"), ""),
            (external.join("bar.py"), ""),
            (venv.join("baz.py"), ""),
        ])?;

        let metadata = ProjectMetadata::discover(&project, &system)?;
        let db = ProjectDatabase::fallible(metadata, system)?;

        let modules = list_modules(&db, db.project().program(&db).resolver_environment(&db));
        assert!(
            modules
                .iter()
                .any(|module| module.name(&db).as_str() == "bar")
        );

        let project_src_root = db
            .files()
            .root(&db, &project_src)
            .expect("project source file root");
        assert_eq!(project_src_root.path(&db), &*project);
        assert_eq!(
            project_src_root.kind_at_time_of_creation(&db),
            FileRootKind::Project
        );

        let external_root = db
            .files()
            .root(&db, &external)
            .expect("external first-party file root");
        assert_eq!(external_root.path(&db), &*external);
        assert_eq!(
            external_root.kind_at_time_of_creation(&db),
            FileRootKind::SearchPath
        );

        let venv_root = db.files().root(&db, &venv).expect("virtualenv file root");
        assert_eq!(venv_root.path(&db), &*venv);
        assert_eq!(
            venv_root.kind_at_time_of_creation(&db),
            FileRootKind::SearchPath
        );

        Ok(())
    }

    fn sorted_paths(db: &ProjectDatabase, files: impl IntoIterator<Item = File>) -> Vec<FilePath> {
        let mut paths: Vec<FilePath> = files
            .into_iter()
            .map(|file| file.path(db).clone())
            .collect();
        paths.sort_by_cached_key(ToString::to_string);
        paths
    }

    // the memory file system writes a path with the host's separator, which a path compares
    // equal through and a string does not
    fn system_paths<const N: usize>(paths: [&str; N]) -> Vec<FilePath> {
        paths.into_iter().map(FilePath::system).collect()
    }

    /// a project of two files and a directory its configuration excludes
    fn project_with_an_excluded_directory() -> anyhow::Result<(MemoryFileSystem, ProjectDatabase)> {
        let system = TestSystem::default();
        let fs = system.memory_file_system().clone();
        let root = SystemPathBuf::from("/project");
        fs.write_files_all([
            (
                root.join("pyproject.toml"),
                "[project]\nname = \"p\"\n\n[tool.ty.src]\nexclude = [\"generated\"]\n",
            ),
            (root.join("manage.py"), ""),
            (root.join("app/views.py"), ""),
            (root.join("generated/out.py"), ""),
        ])?;
        let metadata = ProjectMetadata::discover(&root, &system)?;
        let db = ProjectDatabase::fallible(metadata, system)?;
        Ok((fs, db))
    }

    #[test]
    fn source_files_are_the_whole_project_whatever_the_check_paths() -> anyhow::Result<()> {
        let (_, mut db) = project_with_an_excluded_directory()?;
        let project = db.project();
        let whole = sorted_paths(&db, project.files(&db).iter());
        assert_eq!(
            whole,
            system_paths(["/project/app/views.py", "/project/manage.py"])
        );
        assert_eq!(sorted_paths(&db, project.source_files(&db).iter()), whole);

        project.set_included_paths(&mut db, vec![SystemPathBuf::from("/project/app/views.py")]);

        assert_eq!(
            sorted_paths(&db, project.files(&db).iter()),
            system_paths(["/project/app/views.py"])
        );
        assert_eq!(sorted_paths(&db, project.source_files(&db).iter()), whole);

        Ok(())
    }

    /// whether a call dispatches through the witness table can't depend on which files a run
    /// names, or transpiling one file would write a different call than building the project
    #[test]
    fn a_conformance_is_seen_from_outside_the_check_paths() -> anyhow::Result<()> {
        let system = TestSystem::default();
        let root = SystemPathBuf::from("/project");
        system.memory_file_system().write_files_all([
            (root.join("pyproject.toml"), "[project]\nname = \"p\"\n"),
            (root.join("use.by"), ""),
            (
                root.join("conform.by"),
                "protocol Named:\n    def name(self) -> str\n\nextension int(Named):\n    def name(self) -> str:\n        return \"\"\n",
            ),
        ])?;
        let metadata = ProjectMetadata::discover(&root, &system)?;
        let mut db = ProjectDatabase::fallible(metadata, system)?;
        let project = db.project();
        project.set_included_paths(&mut db, vec![SystemPathBuf::from("/project/use.by")]);

        assert!(*super::project_declares_conformances(&db, project));
        Ok(())
    }

    /// a file named on the command line is transpiled even where the configuration leaves it out,
    /// so its own conformances count
    #[test]
    fn a_conformance_is_seen_in_an_excluded_file_that_is_named() -> anyhow::Result<()> {
        let system = TestSystem::default();
        let root = SystemPathBuf::from("/project");
        system.memory_file_system().write_files_all([
            (
                root.join("pyproject.toml"),
                "[project]\nname = \"p\"\n[tool.ty.src]\nexclude = [\"conform.by\"]\n",
            ),
            (
                root.join("conform.by"),
                "protocol Named:\n    def name(self) -> str\n\nextension int(Named):\n    def name(self) -> str:\n        return \"\"\n",
            ),
        ])?;
        let metadata = ProjectMetadata::discover(&root, &system)?;
        let mut db = ProjectDatabase::fallible(metadata, system)?;
        let project = db.project();
        assert!(!*super::project_declares_conformances(&db, project));

        project.set_included_paths(&mut db, vec![SystemPathBuf::from("/project/conform.by")]);
        assert!(*super::project_declares_conformances(&db, project));
        Ok(())
    }

    #[test]
    fn source_files_follow_files_made_and_removed_outside_the_check_paths() -> anyhow::Result<()> {
        let (fs, mut db) = project_with_an_excluded_directory()?;
        let project = db.project();
        project.set_included_paths(&mut db, vec![SystemPathBuf::from("/project/app/views.py")]);
        project.source_files(&db);

        // an edit can't change which files are the project's, so the walk is kept
        fs.write_file_all("/project/manage.py", "import os\n")?;
        db.apply_changes(&[ChangeEvent::file_content_changed(SystemPathBuf::from(
            "/project/manage.py",
        ))]);
        assert!(!project.source_file_set(&db).is_lazy());

        let urls = SystemPathBuf::from("/project/app/urls.py");
        fs.write_file_all(&urls, "")?;
        db.apply_changes(&[ChangeEvent::Created {
            path: urls,
            kind: CreatedKind::File,
        }]);
        let manage = SystemPathBuf::from("/project/manage.py");
        fs.remove_file(&manage)?;
        db.apply_changes(&[ChangeEvent::Deleted {
            path: manage,
            kind: DeletedKind::File,
        }]);

        assert_eq!(
            sorted_paths(&db, project.source_files(&db).iter()),
            system_paths(["/project/app/urls.py", "/project/app/views.py"])
        );
        assert_eq!(
            sorted_paths(&db, project.files(&db).iter()),
            system_paths(["/project/app/views.py"])
        );

        Ok(())
    }
}

/// What a PEP 723 script's own inline metadata declares it depends on.
///
/// `None` for anything that is not a script, which is what sends a caller on to
/// the project's manifest.
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn script_dependency_manifest(db: &dyn Db, file: File) -> Option<DependencyManifest> {
    let tag = crate::script::script_tag(db, file)?;
    let path = file.path(db).as_system_path()?;
    PyProject::from_toml_str_without_spans(
        tag.metadata(),
        ValueSource::File(Arc::new(path.to_path_buf())),
    )
    .ok()?
    .dependency_manifest()
}

/// What the project's own `pyproject.toml` declares it depends on.
///
/// `None` when there is no `pyproject.toml`, when it cannot be read, or when it
/// says nothing about dependencies. All three mean the same thing to a caller:
/// nothing is known, so nothing is out of place.
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn project_dependency_manifest(db: &dyn Db, project: Project) -> Option<DependencyManifest> {
    let path = project.root(db).join("pyproject.toml");
    let file = system_path_to_file(db, &path).ok()?;
    read_dependency_manifest(db, file)
}

/// What the `pyproject.toml` at `file` declares its project depends on, wherever it is: one below
/// the checked project's root is the manifest of a project inside it.
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
pub fn pyproject_dependency_manifest(db: &dyn Db, file: File) -> Option<DependencyManifest> {
    read_dependency_manifest(db, file)
}

fn read_dependency_manifest(db: &dyn Db, file: File) -> Option<DependencyManifest> {
    let path = file.path(db).as_system_path()?.to_path_buf();
    let source = source_text(db, file);

    PyProject::from_toml_str_without_spans(&source, ValueSource::File(Arc::new(path)))
        .inspect_err(|error| {
            tracing::debug!("Failed to read dependencies from `pyproject.toml`: {error}");
        })
        .ok()?
        .dependency_manifest()
}

/// basedpython: the files of the project (see [`ty_python_semantic::Db::project_files`]).
/// Tracked, so that adding a file invalidates what read the list
#[salsa::tracked(returns(deref), heap_size = ruff_memory_usage::heap_size)]
fn project_file_list(db: &dyn Db, project: Project) -> Box<[File]> {
    project.files(db).iter().collect()
}

/// the interpreter the python environment of `project` has, or why it has none that can be run.
/// `None` where the project has no environment
///
/// an interpreter comes and goes with nothing the settings hold having changed. this is asked again
/// with every change, as nothing is told of what a link leads to, nor of an environment that is not
/// watched. what is made of the answer is only asked again where that is another one: an interpreter
/// that is replaced where it is, that can be run now, or that starts with other `.pth` files or
/// another `pyvenv.cfg` is, and what the one before it said or failed at is no answer about it
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn project_interpreter(
    db: &dyn Db,
    project: Project,
) -> Option<Result<TypeFunctionInterpreter, String>> {
    let environment = project
        .program_settings(db)
        .python_environment
        .as_ref()
        .ok()?
        .as_ref()?;
    db.report_untracked_read();
    // read as files of the database too, so that there is a change once one of them is all that has
    for directory in environment.interpreter_directories() {
        let _ = directory_listing(db, &directory);
    }
    let system = db.system();
    Some(match environment.interpreter(system) {
        Ok(path) => {
            let _ = system_path_to_file(db, &path)
                .map(|file| (file.revision(db), file.permissions(db)));
            let metadata = system.path_metadata(&path).ok();
            let resolver_environment = project.program(db).resolver_environment(db);
            let read_at_start = std::iter::once(environment.sys_prefix().join("pyvenv.cfg"))
                .chain(pth_files(db, resolver_environment).iter().cloned())
                .map(|path| {
                    let _ = system_path_to_file(db, &path).map(|file| file.revision(db));
                    let metadata = system.path_metadata(&path).ok();
                    (path, metadata.as_ref().map(Metadata::revision))
                })
                .collect();
            Ok(TypeFunctionInterpreter {
                read_at_start,
                canonical: system.canonicalize_path(&path).ok(),
                revision: metadata.as_ref().map(Metadata::revision),
                permissions: metadata.as_ref().and_then(Metadata::permissions),
                path,
            })
        }
        Err(why) => Err(format!(
            "the project's python environment, `{}`, {why}",
            &**environment.sys_prefix()
        )),
    })
}

/// basedpython: does any file in the project declare a protocol conformance?
///
/// Dispatching a protocol requirement through the witness table is a
/// whole-program decision (see [`ty_python_semantic::Db::project_declares_conformances`]),
/// and the project is the only thing that can see every file. Tracked, so that
/// adding the first conformance invalidates the call sites that read this.
#[salsa::tracked]
fn project_declares_conformances(db: &dyn Db, project: Project) -> bool {
    // `files` also holds a file named on the command line which the configuration leaves out
    let declares = |file| *ty_python_semantic::declares_conformances(db, file);
    project.files(db).iter().any(declares) || project.source_files(db).iter().any(declares)
}
