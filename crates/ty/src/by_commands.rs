use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Context;
use by_transforms::SoundnessPositions;
use by_transforms::config::{Config, PythonVersion};
use ruff_db::diagnostic::{
    Annotation, Diagnostic, DiagnosticId, DisplayDiagnosticConfig, LintName, ProgramIdentity,
    Severity, Span, SubDiagnostic, SubDiagnosticSeverity, UnifiedFile,
};
use ruff_db::files::system_path_to_file;
use ruff_db::system::{OsSystem, System as _, SystemPath, SystemPathBuf};
use ruff_python_stdlib::identifiers::is_identifier;
use ruff_ranged_value::RangedValue;
use ruff_text_size::TextRange;
use rustc_hash::FxHashSet;
use ty_project::baseline::retain_visible_diagnostics;
use ty_project::metadata::PackagingEnvironment;
use ty_project::metadata::options::{EnvironmentOptions, Options, OutputFormat};
use ty_project::metadata::python_version::SupportedPythonVersion;
use ty_project::{Db, ProjectDatabase, ProjectMetadata};
use ty_site_packages::{PythonEnvironment, SysPrefixPathOrigin, UserPackages};
use walkdir::WalkDir;

use crate::ExitStatus;
use crate::args::LoweringArgs;
use crate::by_collect::{BY_COLLECT_FILENAME, BY_COLLECT_SRC};
use crate::by_lowering::SettledLowering;
use crate::by_reverse_packages::{NamespacePackages, redundant_initializers};
use crate::by_signals::Forwarding;
use by_stage::emit::{
    CheckGate, Emit, Emitted, Transpiled, is_unusable_source, transpile_failure_diagnostic,
};
use by_stage::interpreter::{Interpreter, discover_interpreter};
use by_stage::packages::{
    PackageKind, directory_packages, installs, marked_directories, stage_package_initializers,
    staged_packages,
};
use by_stage::project::{
    BY_SOURCES, COMPILABLE_SOURCES, CheckedAgainst, DiscoveredProject, FrozenProjectDatabase,
    Rebuilder, build_project_db, build_project_db_for, build_run_project_db, may_contain_sources,
    module_roots, source_files,
};
use by_stage::record::{BuildRecord, SearchPathRecord, parse_soundness, stage_build_record};
use by_stage::retranspile::{RUN_RECORD_FILENAME, Retranspile, RunRecord};
use by_stage::run_cache::{self, PublishedRun, RunCache};
use by_stage::run_module::Entry;
use by_stage::run_notes::{Level, Note};
use by_stage::runtime::RuntimeLayout;
use by_stage::sourcemap::{
    BY_SOURCEMAP_FILENAME, OwnCode, TracebackEntry, sourcemap_module, stage_module,
    write_sourcemap_module,
};
use by_stage::staging::{
    RunStart, Staging, TreeLayout, laid_out_transpile, portable, shipped_sources,
    transpiled_extension,
};
use by_stage::verbatim::stage_verbatim;

/// The transpile config for a command whose `--min-version` is optional.
///
/// Without the flag the target is the version the project configures, so that the
/// checker and the emitter agree about which python this project is for. Outside a
/// project — `by transpile` reading a lone file — the transpiler's own default
/// stands in, as it does for a project that could not be discovered.
fn version_config(
    min_version: Option<&str>,
    project: Option<&ResolvedProject>,
) -> anyhow::Result<Config> {
    match min_version {
        Some(spelled) => parse_version(spelled),
        None => Ok(Config {
            min_version: project.map_or_else(
                || Config::default().min_version,
                ResolvedProject::python_version,
            ),
            ..Config::default()
        }),
    }
}

/// the options that have ty analyse a project at `version`, the python a command's output is for
fn analysed_at(version: PythonVersion) -> anyhow::Result<Options> {
    let version = SupportedPythonVersion::try_from(version)
        .map_err(|version| anyhow::anyhow!("ty cannot analyse a project at python {version}"))?;
    Ok(Options {
        environment: Some(EnvironmentOptions {
            python_version: Some(RangedValue::cli(version)),
            ..EnvironmentOptions::default()
        }),
        ..Options::default()
    })
}

fn parse_version(s: &str) -> anyhow::Result<Config> {
    let version = s
        .parse::<PythonVersion>()
        .map_err(|_| anyhow::anyhow!("unknown Python version {s:?} — use e.g. 3.12"))?;
    Ok(Config {
        min_version: version,
        ..Config::default()
    })
}

impl LoweringArgs {
    /// Fold the lowering options this command was given into a config already
    /// carrying its target version.
    fn apply(&self, config: &mut Config, project: Option<&ResolvedProject>) -> anyhow::Result<()> {
        self.fold(
            &SettledLowering::from(self),
            config,
            project,
            SoundnessPositions::defaults(),
        )
    }

    /// [`apply`](Self::apply) for what goes into the build tree, where the
    /// project's `build.soundness` stands in for a `--soundness` nobody gave.
    ///
    /// `by build` is also the only command a `--wheels` release runs inside itself.
    /// A release settles these once and hands them down, so a build that is one
    /// of several inside one lowers the way the release asked rather than the
    /// way its own command line reads — the backend passes no lowering options
    /// on, so that command line is not the user's anyway. One that settled no
    /// soundness leaves it to the command line and the project.
    ///
    /// Every other command keeps [`apply`](Self::apply). These options change
    /// what the emitted python does, and a variable left in the environment
    /// must not silently re-lower a `by transpile` that was given options of its
    /// own.
    fn apply_for_build(
        &self,
        config: &mut Config,
        project: &ResolvedProject,
    ) -> anyhow::Result<()> {
        let mut settled = crate::by_lowering::settled_by_the_release()
            .unwrap_or_else(|| SettledLowering::from(self));
        if settled.soundness.is_none() {
            settled.soundness.clone_from(&self.soundness);
        }
        self.fold(
            &settled,
            config,
            Some(project),
            by_stage::emit::build_soundness(&project.options),
        )
    }

    /// Fold settled lowering options into a config already carrying its target
    /// version.
    ///
    /// The lowerings `project` configures belong to every command that emits
    /// python, so they are read here rather than at each command's own config.
    /// Without a project the transpiler's own defaults stand.
    ///
    /// `unasked_soundness` is what is checked where no `--soundness` was given.
    fn fold(
        &self,
        lowering: &SettledLowering,
        config: &mut Config,
        project: Option<&ResolvedProject>,
        unasked_soundness: SoundnessPositions,
    ) -> anyhow::Result<()> {
        // destructured for the same reason the arguments are on the way in: an
        // option carried across but never applied is dropped just as quietly as
        // one never carried
        let SettledLowering {
            soundness,
            runtime_raises_checks,
            no_unique_loop_bindings,
        } = lowering;
        config.soundness = match soundness {
            Some(spec) => parse_soundness(spec)?,
            None => unasked_soundness,
        };
        config.runtime_raises_checks = *runtime_raises_checks;
        config.unique_loop_bindings = !*no_unique_loop_bindings;
        if let Some(project) = project {
            config.float_literals = project.float_literals();
            config.lazy_imports = by_stage::emit::lazy_imports(&project.options);
        }
        // only what was asked for explicitly. what the build can work out for
        // itself needs the project root, which is settled after this
        config.stamps = by_stage::stamps::parse_explicit(&self.stamps)?;
        Ok(())
    }
}

// ── run ──────────────────────────────────────────────────────────────────────

/// How `by run` was invoked, beyond what it is running.
///
/// The choices a caller makes about the *process*: which interpreter, what
/// stands in front of it, whether its modules are compiled first, which
/// directory it runs in, and whether what it runs is measured. [`CompileFlags`] groups `by compile`'s for the same
/// reason.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RunFlags<'a> {
    /// Compile every imported module to a native extension first.
    pub(crate) compiled: bool,
    /// `--in-build`, which is refused: there is no staged tree to run the program in
    pub(crate) in_build: bool,
    /// `--python`: the interpreter, or the environment holding it.
    pub(crate) python: Option<&'a Path>,
    /// `--launcher`: a program to start the interpreter through.
    pub(crate) launcher: Option<&'a Path>,
    /// `--coverage`: where to write an LCOV report of what ran.
    pub(crate) coverage: Option<&'a Path>,
    /// `--profile`: where to write a `pstats` snapshot of where the time went
    pub(crate) profile: Option<&'a Path>,
    /// `--notes`: where to write what `by run` says once the program has ended, rather than
    /// on stderr
    pub(crate) notes: Option<&'a Path>,
    /// `--source-root`: directories the project's modules resolve from besides its own
    pub(crate) source_roots: &'a [SystemPathBuf],
}

/// what a run is for
#[derive(Clone, Copy)]
pub(crate) enum RunTarget<'a> {
    /// `by run`'s program: the module named or the file whose path was given, or the project's
    /// entry point
    Module(Option<&'a str>),
    /// a `by repl` session, which starts in the module named or the file whose path was given,
    /// as `by run` takes one, or in none of the project's
    Session(Option<&'a str>),
}

/// what `by run` and `by repl` know before they write anything: the project resolved and read,
/// the interpreter the program runs on, what it is transpiled for, and what runs as `__main__`
struct PreparedRun {
    /// where the command was invoked, which is where the program runs
    cwd: PathBuf,
    project: ResolvedProject,
    interpreter: Interpreter,
    config: Config,
    db: FrozenProjectDatabase,
    handles: Vec<(PathBuf, ruff_db::files::File)>,
    rebuilder: Rebuilder,
    root: PathBuf,
    roots: Vec<PathBuf>,
    entry: Option<Entry>,
    /// the stamps the run was given, which `config` holds with those it worked out for itself
    given_stamps: BTreeMap<String, String>,
    /// what the program is checked against, `None` for the project's own environment
    checked_against: Option<CheckedAgainst>,
}

/// resolve and read the project around the working directory for `target`, on the interpreter
/// `python_flag` names or discovery finds, for a program whose modules go to `out`, which is
/// none of the project's directories. `Err` is the exit status of one that cannot run, having
/// said why
#[allow(clippy::print_stderr)]
fn prepare_run(
    min_version: Option<&str>,
    lowering: &LoweringArgs,
    python_flag: Option<&Path>,
    run_target: RunTarget<'_>,
    out: &Path,
    source_roots: &[SystemPathBuf],
) -> anyhow::Result<Result<PreparedRun, ExitStatus>> {
    let cwd = std::env::current_dir().context("failed to get current directory")?;
    // a script can be opened or it cannot, which needs nothing of the project: python says so
    // before it runs anything, and so does this, before the project is read
    if let RunTarget::Module(Some(argument)) | RunTarget::Session(Some(argument)) = run_target
        && let Some(refusal) = by_stage::run_module::unopenable(&cwd, argument)
    {
        eprintln!("by: {refusal}");
        return Ok(Err(ExitStatus::Error));
    }
    // one resolution of the project, for the environment and the target version
    // both: they are two readings of the same configuration and must not be able
    // to disagree
    let project = ResolvedProject::discover(&cwd, source_roots)?;
    let environment = RunEnvironment::discover(&project, python_flag)?;
    let checked_against = environment.checked_against();
    let RunEnvironment { interpreter, probe } = environment;
    let probe = probe.ok();
    let python = interpreter.path.clone();
    // `run` executes on a specific interpreter, so by default target *its*
    // version: the emitted code (dataclass `slots=`, PEP 695 syntax, …) must
    // match what that python actually supports. an explicit `--min-version`
    // wins, but it cannot exceed the interpreter — that would emit code the
    // interpreter cannot parse
    let probed = probe.as_ref().map(|probe| probe.version);
    let mut config = match (min_version, probed) {
        (Some(flag), probed) => {
            let config = parse_version(flag)?;
            if let Some(found) = probed
                && config.min_version > found
            {
                anyhow::bail!(
                    "--min-version {flag} is newer than the interpreter this would run on: \
                     `{python}` is {found}, from {}",
                    interpreter.origin
                );
            }
            config
        }
        (None, Some(version)) => Config {
            min_version: version,
            ..Config::default()
        },
        (None, None) => Config::default(),
    };
    // a program written for the python the project declares cannot be run by an
    // older one: the source itself may use syntax that python has no lowering
    // for (`match`, for one), and the failure lands as a `SyntaxError` inside
    // generated code rather than as anything the author can act on
    if let Some(found) = probed
        && let Some(configured) = project.declared_python_version()
    {
        if min_version.is_none() && found < configured {
            anyhow::bail!(
                "this project targets python {configured}, but the interpreter this would run on \
                 is {found}: `{python}`, from {}\n       \
                 use an interpreter that is {configured} or newer, or pass \
                 `--min-version {found}` to build for this one",
                interpreter.origin
            );
        }
    }
    lowering.apply(&mut config, Some(&project))?;
    let given_stamps = config.stamps.clone();
    let target = config.min_version.to_string();
    by_stage::stamps::fill_discovered(&mut config.stamps, project.root(), Some(&target));
    let (db, handles, rebuilder, root) =
        build_run_project_db(&project.discovered, checked_against.as_ref())?;
    let roots = module_roots(&db, &root);

    // an explicit module always wins; otherwise the project's configured entry
    // point stands in for it. resolving before the (much slower) check means a
    // project with neither fails immediately rather than after transpiling
    let entry = match run_target {
        RunTarget::Module(Some(argument)) | RunTarget::Session(Some(argument)) => Some(
            by_stage::run_module::run_argument(&db, &root, &roots, out, &cwd, argument)?,
        ),
        RunTarget::Module(None) => match by_stage::run_module::configured_main(&db) {
            Some(main) => Some(Entry::Module(main)),
            None => anyhow::bail!(
                "no module given and no entry point configured — \
                 name a module (`by run main`) or set `run.main` in the project configuration"
            ),
        },
        RunTarget::Session(None) => None,
    };

    Ok(Ok(PreparedRun {
        cwd,
        project,
        interpreter,
        config,
        db,
        handles,
        rebuilder,
        root,
        roots,
        entry,
        given_stamps,
        checked_against,
    }))
}

/// what `by run` and `by repl` both start from: the project checked and transpiled into the run
/// cache, and what runs as `__main__`
pub(crate) struct InPlaceRun {
    /// where the command was invoked, which is where the program runs
    pub(crate) cwd: PathBuf,
    pub(crate) interpreter: Interpreter,
    /// what the project was transpiled for: the interpreter's version unless told otherwise
    pub(crate) config: Config,
    /// the means to build the project's db again, unfrozen
    pub(crate) rebuilder: Rebuilder,
    /// the run's directory in the cache, which holds the runner
    pub(crate) run: PublishedRun,
    /// what runs as `__main__`: the module or file `by run` runs, or the one a session starts in
    pub(crate) entry: Option<Entry>,
    /// the directory at the head of `sys.path`, where python puts it for how the program starts:
    /// a module runs as `python -m` run in the project root runs one, with the project root there,
    /// and a file as python runs a script, with its own directory there
    pub(crate) head: Vec<PathBuf>,
}

/// check and transpile the project around the working directory into the run cache for `target`
/// to run out of in place, on the interpreter `python_flag` names or discovery finds, its modules
/// compiled to extensions too when `compiled`. `Err` is the exit status of a project that cannot
/// run, having said why. under [`CheckGate::ParseErrorsOnly`] that is never one whose modules
/// could not all be transpiled: each that could not is a module of the program that raises, as it
/// is imported, the error python raises for a module it cannot compile, see
/// [`by_stage::emit::Uncompilable`]
pub(crate) fn stage_in_place(
    min_version: Option<&str>,
    lowering: &LoweringArgs,
    python_flag: Option<&Path>,
    compiled: bool,
    run_target: RunTarget<'_>,
    gate: CheckGate,
    source_roots: &[SystemPathBuf],
) -> anyhow::Result<Result<InPlaceRun, ExitStatus>> {
    let cache_root = run_cache::cache_root(user_cache_dir().as_deref())?;
    let PreparedRun {
        cwd,
        project,
        interpreter,
        config,
        db,
        handles,
        rebuilder,
        root,
        roots,
        entry,
        given_stamps,
        checked_against,
    } = match prepare_run(
        min_version,
        lowering,
        python_flag,
        run_target,
        &cache_root,
        source_roots,
    )? {
        Ok(prepared) => prepared,
        Err(status) => return Ok(Err(status)),
    };
    let mut cache = RunCache::open(&cache_root, &root)?;
    let mut entries: Vec<TracebackEntry> = Vec::new();
    // one copy of the runtime, beside the runner: no module of the project has a copy beside it
    // to import
    let mut layout = RuntimeLayout::unshipped();
    let mut requirements = by_transforms::RuntimeRequirements::default();
    let emitted = by_stage::emit::check_and_transpile(
        &db,
        &handles,
        &mut Emit {
            config: &config,
            gate,
            answers_for: None,
            rebuilder: &rebuilder,
            requirements: &mut requirements,
            runtime: Some(&mut layout),
            roots: &roots,
            root: &root,
        },
        |emitted| {
            // a stub is never imported
            if emitted.by_path.extension() != Some(OsStr::new("byi")) {
                entries.push(cache.store_module(emitted)?);
            }
            Ok(())
        },
    )?;
    if !emitted.diagnostics.is_empty() {
        render_diagnostics(&db, &emitted.diagnostics)?;
    }
    let status = transpile_status(&emitted);
    if gate == CheckGate::AllErrors && !matches!(status, ExitStatus::Success) {
        return Ok(Err(status));
    }
    // a stub that is not transpiled is never imported either
    let uncompilable: BTreeMap<String, serde_json::Value> = emitted
        .not_emitted
        .iter()
        .filter(|module| module.by_path.extension() != Some(OsStr::new("byi")))
        .map(|module| {
            Ok((
                module.by_path.display().to_string(),
                serde_json::to_value(&module.uncompilable)?,
            ))
        })
        .collect::<anyhow::Result<_>>()?;
    let start = match &entry {
        Some(Entry::Script(script)) => RunStart::Script(script.file.clone()),
        Some(Entry::Module(_)) | None => RunStart::Module,
    };
    let in_place = by_stage::staging::lay_out_modules(&db, &root, &roots, &start)?;
    let head: Vec<PathBuf> = vec![start.head(&root)];
    // a module is built as named below the directory at the head of `sys.path` or a directory of
    // the search path, the nearest holding it
    let search_path: Vec<PathBuf> = head
        .iter()
        .chain(&in_place.extra)
        .chain(&in_place.roots)
        .cloned()
        .collect();
    let extensions = match &entry {
        Some(entry) if compiled => {
            // no added context: every way `probe` fails names the interpreter
            let toolchain = by_build::Toolchain::probe(&interpreter.path)?;
            compile_in_place(
                &mut cache,
                &db,
                &project,
                checked_against.as_ref(),
                &entries,
                entry,
                &search_path,
                &toolchain,
                &running_compile_options(&project, config.clone()),
            )?
        }
        _ => Vec::new(),
    };
    let packages = directory_packages(
        &db,
        &roots,
        handles.iter().map(|(source, _)| source.as_path()),
    );
    let runtime = runtime_source(&requirements);
    let runner = runner_source()?;
    let project = project_module(
        &root,
        &RunProject {
            packages: &packages,
            directories: &in_place.directories,
            modules: &in_place.modules,
            left_out: &in_place.left_out,
            top_level: &in_place.top_level,
            runtime_packages: &in_place.runtime_packages,
            extra: &in_place.extra,
            roots: &in_place.roots,
            by: &std::env::current_exe()
                .context("could not find the `by` executable a program runs to transpile again")?,
            extensions: &extensions,
            uncompilable: &uncompilable,
        },
    )?;
    // the stamps the run worked out for itself, `BUILT_AT` among them, are left out: they are
    // worked out again for a module transpiled again, which is transpiled out of the project as it
    // is then. kept, they would make each run's directory a new one
    let record = RunRecord::new(
        &root,
        &roots,
        &layout,
        &Config {
            stamps: given_stamps,
            ..config.clone()
        },
        &db,
        &start,
    )?
    .render()?;
    let boot = boot_module(config.min_version);
    let run = cache.publish(|tree| {
        let own = OwnCode {
            launcher: Some(PathBuf::from(BY_RUNNER_FILENAME)),
            files: [
                BY_PROJECT_FILENAME,
                BY_REPL_FILENAME,
                BY_PYTEST_PLUGIN_FILENAME,
                BY_DJANGO_FILENAME,
                BY_TEAMCITY_FILENAME,
                BY_COVERAGE_PLUGIN_FILENAME,
                BY_COLLECT_FILENAME,
                BY_SITECUSTOMIZE_PATH,
                BY_BOOT_PATH,
            ]
            .iter()
            .map(PathBuf::from)
            .chain(layout.files())
            .collect(),
        };
        let mut files = vec![
            (
                PathBuf::from(BY_SOURCEMAP_FILENAME),
                sourcemap_module(&entries, tree, &own)?,
            ),
            (PathBuf::from(BY_RUNNER_FILENAME), runner.clone()),
            (PathBuf::from(BY_REPL_FILENAME), BY_REPL_SRC.to_owned()),
            (PathBuf::from(BY_PROJECT_FILENAME), project.clone()),
            (PathBuf::from(RUN_RECORD_FILENAME), record.clone()),
            (
                PathBuf::from(BY_SITECUSTOMIZE_PATH),
                BY_SITECUSTOMIZE_SRC.to_owned(),
            ),
            (PathBuf::from(BY_BOOT_PATH), boot.clone()),
            (
                PathBuf::from(BY_PYTEST_PLUGIN_FILENAME),
                BY_PYTEST_PLUGIN_SRC.to_owned(),
            ),
            (PathBuf::from(BY_DJANGO_FILENAME), BY_DJANGO_SRC.to_owned()),
            (
                PathBuf::from(BY_TEAMCITY_FILENAME),
                BY_TEAMCITY_SRC.to_owned(),
            ),
            (
                PathBuf::from(BY_COVERAGE_PLUGIN_FILENAME),
                BY_COVERAGE_PLUGIN_SRC.to_owned(),
            ),
            (
                PathBuf::from(BY_COLLECT_FILENAME),
                BY_COLLECT_SRC.to_owned(),
            ),
        ];
        files.extend(BY_PYTEST_DISTRIBUTION.iter().map(|(name, text)| {
            (
                Path::new(BY_PYTEST_DISTRIBUTION_DIR).join(name),
                (*text).to_owned(),
            )
        }));
        files.extend(layout.files().map(|file| (file, runtime.clone())));
        Ok(files)
    })?;
    Ok(Ok(InPlaceRun {
        cwd,
        interpreter,
        config,
        rebuilder,
        run,
        entry,
        head,
    }))
}

/// the user cache directory `by` shares with ty, which `by run` keeps its cache in
fn user_cache_dir() -> Option<PathBuf> {
    let cwd = SystemPathBuf::from_path_buf(std::env::current_dir().ok()?).ok()?;
    OsSystem::new(&cwd)
        .cache_dir()
        .map(SystemPathBuf::into_std_path_buf)
}

/// what `by run --compiled` builds the project's modules with, transpiled for `config`
fn running_compile_options(project: &ResolvedProject, config: Config) -> by_build::Options {
    let mut options = by_build::Options {
        fallback: Some(config),
        language: by_irbuild::Language::default(),
        ..by_build::Options::default()
    };
    project.apply_compile_options(&mut options);
    options
}

/// the project `by run --compiled` lowers the program's modules out of: checked against the
/// packages the program runs with, and analysed at the version of the interpreter it builds for,
/// which is the version the python of each module's interpreted definitions is transpiled for
struct RunLowering {
    db: FrozenProjectDatabase,
    files: HashMap<PathBuf, ruff_db::files::File>,
}

impl RunLowering {
    fn build(
        project: &ResolvedProject,
        checked_against: Option<&CheckedAgainst>,
        options: &by_build::Options,
        toolchain: &by_build::Toolchain,
    ) -> anyhow::Result<Self> {
        let (db, files, _, _) = build_project_db_for(
            &project.discovered,
            BY_SOURCES,
            None,
            checked_against,
            Some(by_build::analysis_version(options, Some(toolchain))),
            None,
        )?;
        Ok(Self {
            db,
            files: files.into_iter().collect(),
        })
    }

    /// the module `entry` describes lowered for `by run --compiled` to build as `name`
    fn lower(
        &self,
        entry: &TracebackEntry,
        name: by_ir::ModuleName,
        options: &by_build::Options,
    ) -> anyhow::Result<by_ir::function::ModuleIr> {
        let db = &*self.db;
        let file = self.files.get(&entry.by_path).copied().with_context(|| {
            format!(
                "{} is not in the project the run compiles",
                entry.by_path.display()
            )
        })?;
        // the native module has to be built from the text the transpile ran on, which the
        // sourcemap and its digest describe, and this database read the file again
        if ruff_db::source::source_text(db, file).as_str() != entry.by_source {
            anyhow::bail!(
                "{} changed while the run was compiling it — run it again",
                entry.by_path.display()
            );
        }
        let program_file = ty_python_semantic::Db::program_file(db, file);
        let parsed = ruff_db::parsed::parsed_module(db, program_file.python_file(db)).load(db);
        let model = ty_python_semantic::LoweringModel::new(db, program_file);
        let mut lowered = by_irbuild::build_module(
            db,
            &model.program_environment(),
            &model,
            parsed.suite(),
            name,
            options.lowering(),
        );
        lowered.lines = Some(by_ir::function::LineTable::new(
            entry.by_path.display().to_string(),
            &entry.by_source,
        ));
        Ok(lowered)
    }
}

/// say that `by run --compiled` compiled none of the program's modules, `entry` alone running
/// from the project
#[allow(clippy::print_stderr)]
fn nothing_to_compile(entry: &Entry) {
    let entry = match entry {
        Entry::Module(module) => format!("`{module}` is the entry module"),
        Entry::Script(script) => format!("`{}` is the entry script", script.file.display()),
    };
    eprintln!(
        "note: {entry}, which has to run as `__main__` from source — nothing else to compile"
    );
}

/// a `.by` module of a program that `by run --compiled` built an extension of
struct CompiledModule {
    /// the `.by`
    by_path: PathBuf,
    /// the name it was built for, the only one it is imported under as its extension
    name: String,
    /// the extension, in the run cache
    extension: PathBuf,
    /// the digest of the `.by` it was built from, which a module saved since no longer has
    digest: String,
}

/// the name the program with `search_path` on `sys.path` imports the `.by` at `by_path` as: its
/// path below the nearest directory of `search_path` holding it, dotted. `None` when none holds it
///
/// the nearest, since a directory of the search path is the root of a module tree rather than a
/// package of another: a src-layout project's `src/pkg/m.by` is `pkg.m`, as a build, which merges
/// the two into one, and the checker read it, and not `src.pkg.m`
fn in_place_module_name(search_path: &[PathBuf], by_path: &Path) -> Option<by_ir::ModuleName> {
    let canonical = |path: &Path| dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let by_path = canonical(by_path);
    let relative = search_path
        .iter()
        .map(|directory| canonical(directory))
        .filter_map(|directory| Some(by_path.strip_prefix(directory).ok()?.to_path_buf()))
        .min_by_key(|relative| relative.components().count())?;
    directories_import_names(&relative).ok()?;
    dotted_module_name(&relative).ok()
}

/// build an extension of each of `entries`, a program's modules, into the run cache `cache`, for
/// the program to run `main` of with `search_path` on `sys.path`: each
/// under the name the program imports it as. a module that has none, and the one that runs as
/// `__main__`, which takes a code object, run their transpiles
#[expect(
    clippy::too_many_arguments,
    reason = "each is a separate input the run already holds"
)]
fn compile_in_place(
    cache: &mut RunCache,
    db: &ProjectDatabase,
    project: &ResolvedProject,
    checked_against: Option<&CheckedAgainst>,
    entries: &[TracebackEntry],
    main: &Entry,
    search_path: &[PathBuf],
    toolchain: &by_build::Toolchain,
    options: &by_build::Options,
) -> anyhow::Result<Vec<CompiledModule>> {
    let canonical = |path: &Path| dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let main_file = match main {
        Entry::Module(module) => by_stage::run_module::module_file(db, module)
            .and_then(|file| Some(canonical(file.path(db).as_system_path()?.as_std_path()))),
        Entry::Script(script) => Some(canonical(&script.file)),
    };
    let mut compiled = Vec::new();
    let mut lowering: Option<RunLowering> = None;
    for entry in entries {
        if main_file.as_ref() == Some(&canonical(&entry.by_path)) {
            continue;
        }
        let Some(name) = in_place_module_name(search_path, &entry.by_path) else {
            continue;
        };
        let dotted = name.dotted().to_owned();
        let lowering = match &mut lowering {
            Some(lowering) => lowering,
            None => lowering.insert(RunLowering::build(
                project,
                checked_against,
                options,
                toolchain,
            )?),
        };
        let extension = lowering
            .lower(entry, name, options)
            .and_then(|lowered| {
                by_build::prepare_lowered(lowered, &entry.by_source, toolchain, options)
            })
            .and_then(|prepared| {
                cache.store_extension(
                    &prepared.identity(toolchain),
                    &toolchain.ext_suffix,
                    |directory| {
                        prepared
                            .build(toolchain, directory)?
                            .extension
                            .context("a build compiles an extension")
                    },
                )
            })
            .with_context(|| format!("could not compile {}", entry.by_path.display()))?;
        compiled.push(CompiledModule {
            by_path: entry.by_path.clone(),
            name: dotted,
            extension,
            digest: entry.by_digest.clone(),
        });
    }
    if compiled.is_empty() {
        nothing_to_compile(main);
    }
    Ok(compiled)
}

/// `by run`: run the program against the project's own directories, its `.by` modules imported
/// from their transpiles in the run cache
#[allow(clippy::exit, clippy::print_stderr)]
pub(crate) fn cmd_run(
    module: Option<&str>,
    args: &[String],
    min_version: Option<&str>,
    lowering: &LoweringArgs,
    flags: RunFlags<'_>,
) -> anyhow::Result<ExitStatus> {
    let RunFlags {
        compiled,
        in_build,
        python: python_flag,
        launcher,
        coverage,
        profile,
        notes: notes_file,
        source_roots,
    } = flags;
    if in_build {
        eprintln!(
            "by: `--in-build` is no longer taken: there is no staged tree to run in, since `by run` \
             runs every program against the project's own directories. a test runner given the \
             project's files finds its `.by` test modules there, as `by run pytest \
             tests/test_x.by` collects them"
        );
        return Ok(ExitStatus::Error);
    }
    let notes_file = fresh_notes_file(notes_file)?;
    let signals = Forwarding::install().context("could not handle the signals that end a run")?;
    let InPlaceRun {
        cwd,
        interpreter,
        config: _,
        rebuilder: _,
        run,
        entry,
        head,
    } = match stage_in_place(
        min_version,
        lowering,
        python_flag,
        compiled,
        RunTarget::Module(module),
        CheckGate::AllErrors,
        source_roots,
    )? {
        Ok(run) => run,
        Err(status) => return Ok(status),
    };
    let entry = entry.context("a program runs what it is given or the configured entry point")?;
    let mut command = interpreter_command(&interpreter.path, launcher);
    runner_environment(&mut command, &run);
    command.arg(run.dir().join(BY_RUNNER_FILENAME));
    for directory in &head {
        command.arg("--path").arg(directory);
    }
    let measured = measured_file(&mut command, coverage)?;
    let snapshot = fresh_file(&cwd, profile)?;
    if let Some(snapshot) = &snapshot {
        command.arg("--profile").arg(snapshot);
    }
    match &entry {
        Entry::Module(module) => command.arg(module),
        // the file that runs is the project's own, `__file__` the path to it as it was typed,
        // made absolute, and `sys.argv[0]` as it was typed
        Entry::Script(script) => command
            .arg("--script")
            .arg(&script.file)
            .arg(&script.absolute)
            .arg(&script.argument),
    };
    let status = run_program(
        &signals,
        command.args(args).current_dir(&cwd),
        launcher,
        &interpreter,
    )?;
    let mut code = exit_code(status);
    let mut notes = Vec::new();
    // what ran out of the cache is by's own, the project's `.by` modules having run at their lines
    report_coverage(
        coverage,
        measured.as_ref(),
        &cwd,
        run.project(),
        &mut code,
        &mut notes,
    );
    if let Some(snapshot) = &snapshot
        && !snapshot.is_file()
    {
        notes.push(no_profile_note());
    }
    if !tell(&notes, notes_file.as_deref()) && code == 0 {
        code = 1;
    }
    drop(measured);
    // `process::exit` skips destructors: the run directory's lock goes with the process
    drop(run);
    drop(signals);
    std::process::exit(code);
}

/// start the program's own python, which runs `command`, with the run's `boot` directory at the head
/// of its `PYTHONPATH`, so that python's `site` runs the run's `sitecustomize` rather than the first
/// one of the program's search paths, which the runner runs once it has given the program the
/// import support, as the run's `sitecustomize` does in a python the program starts
pub(crate) fn runner_environment(command: &mut Command, run: &PublishedRun) {
    let boot = run.dir().join("boot");
    // python reads an empty one as none, and an empty entry as the working directory
    let inherited =
        std::env::var_os(ty_static::EnvVars::PYTHONPATH).filter(|inherited| !inherited.is_empty());
    let paths = std::iter::once(boot).chain(
        inherited
            .iter()
            .flat_map(|inherited| std::env::split_paths(inherited).collect::<Vec<_>>()),
    );
    if let Ok(joined) = std::env::join_paths(paths) {
        command.env(ty_static::EnvVars::PYTHONPATH, joined);
    }
    command.env("_BY_RUNNER", "1");
    // where the pythons of a program run under `--coverage` write what they measured, which the
    // runner sets for the program's own: one this program inherited is another run's
    command.env_remove("_BY_COVERAGE");
    command.env_remove("_BY_COVERAGE_CONFIG");
}

/// where the runner `command` starts writes what it measured for `--coverage`, which it is told,
/// in a temporary directory outside anything the program can see, where each python the program
/// starts writes what it measured too. `None` without `--coverage`
fn measured_file(
    command: &mut Command,
    coverage: Option<&Path>,
) -> anyhow::Result<Option<(tempfile::TempDir, PathBuf)>> {
    if coverage.is_none() {
        return Ok(None);
    }
    let dir = tempfile::TempDir::new().context("failed to create temp directory")?;
    let file = dir.path().join("measured.json");
    command.arg("--coverage").arg(&file);
    Ok(Some((dir, file)))
}

/// write the `--coverage` report, at `report` relative to `cwd`, of what the runner measured into
/// `measured` and what each python the program started measured beside it, as
/// [`crate::by_coverage::write_report`] writes it from what ran out of `own`, by's own directory.
/// a report that could not be written fails a program that succeeded, and one the program left no
/// measurement for is noted, as is each interpreter of the program's that measured nothing
fn report_coverage(
    report: Option<&Path>,
    measured: Option<&(tempfile::TempDir, PathBuf)>,
    cwd: &Path,
    own: &Path,
    code: &mut i32,
    notes: &mut Vec<Note>,
) {
    let (Some(report), Some((dir, file))) = (report, measured) else {
        return;
    };
    if file.is_file() {
        let written = measured_files(dir.path(), file).and_then(|measured| {
            crate::by_coverage::write_report(&measured, &cwd.join(report), own)
        });
        match written {
            Ok(unmeasured) => notes.extend(unmeasured.into_iter().map(|interpreter| {
                Note::new(
                    Level::Warning,
                    format!(
                        "a python the program started, {interpreter}, cannot import coverage.py, \
                         so what it ran is not in the coverage report"
                    ),
                )
            })),
            Err(error) => {
                notes.push(Note::new(
                    Level::Error,
                    format!("no coverage report was written: {error:#}"),
                ));
                if *code == 0 {
                    *code = 1;
                }
            }
        }
    } else if *code != 2 {
        // 2 is the runner refusing to start without coverage.py, which it has said already
        notes.push(Note::new(
            Level::Warning,
            "no coverage report was written: the program ended without returning to `by run`, \
             as one that calls `os._exit`, replaces itself with `os.exec*` or is killed by a \
             signal does",
        ));
    }
}

/// what the pythons of a run wrote into `dir`, the program's own python's, `program`, first: a
/// python still writing has written none, and one that ended before it finished, a part
fn measured_files(dir: &Path, program: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut others = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("could not read {}", dir.display()))? {
        let path = entry
            .with_context(|| format!("could not read {}", dir.display()))?
            .path();
        if path != program
            && path
                .extension()
                .is_some_and(|extension| extension == "json")
        {
            others.push(path);
        }
    }
    others.sort();
    Ok(std::iter::once(program.to_path_buf())
        .chain(others)
        .collect())
}

/// the file `--notes` names, ready for this run: its directory made, and notes an earlier run
/// left gone, which would read as this run's when this one ends before the program does, as one
/// whose project does not check does
fn fresh_notes_file(notes_file: Option<&Path>) -> anyhow::Result<Option<PathBuf>> {
    let cwd = std::env::current_dir().context("failed to get current directory")?;
    fresh_file(&cwd, notes_file)
}

/// `file` joined to `cwd`, ready for the run to write: its directory made, and what an earlier run
/// left there gone, which would read as this run's when this one leaves none
fn fresh_file(cwd: &Path, file: Option<&Path>) -> anyhow::Result<Option<PathBuf>> {
    let Some(file) = file else {
        return Ok(None);
    };
    let file = cwd.join(file);
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    match fs::remove_file(&file) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("could not replace {}", file.display()))
        }
        _ => Ok(Some(file)),
    }
}

/// the command starting `python`, through `launcher` when there is one
///
/// a launcher goes in front of the interpreter rather than in place of it. a debugger that has to
/// *be* the process the program runs in used to get there as `--python`, which switched discovery
/// off and left it to name an interpreter it could only guess at — and to tell the version probe
/// apart from the program, since both were sent to it
fn interpreter_command(python: &str, launcher: Option<&Path>) -> Command {
    match launcher {
        Some(launcher) => {
            let mut command = Command::new(launcher);
            command.arg(python);
            command
        }
        None => Command::new(python),
    }
}

/// run `command`, the program on `interpreter` through `launcher` when there is one, with the
/// signals that end a run passed on to it
fn run_program(
    signals: &Forwarding,
    command: &mut Command,
    launcher: Option<&Path>,
    interpreter: &Interpreter,
) -> anyhow::Result<std::process::ExitStatus> {
    let python = &interpreter.path;
    signals.run(command).with_context(|| match launcher {
        Some(launcher) => format!(
            "could not run the launcher `{}` for `{python}`, the interpreter from {}",
            launcher.display(),
            interpreter.origin
        ),
        None => format!(
            "could not run `{python}`, the interpreter from {}",
            interpreter.origin
        ),
    })
}

/// what `by run` says of a profile the program left no snapshot of
fn no_profile_note() -> Note {
    Note::new(
        Level::Warning,
        "no profile was written: the program ended without returning to `by run`, as one that \
         calls `os._exit`, replaces itself with `os.exec*` or is killed by a signal does",
    )
}

/// say `notes` on stderr, or write them to `file`, one json object a line, when there is one.
/// a file that cannot be written gets them on stderr instead, after saying why, and `false`
#[expect(clippy::print_stderr)]
fn tell(notes: &[Note], file: Option<&Path>) -> bool {
    if let Some(file) = file {
        let written = notes
            .iter()
            .map(|note| note.to_json_line().map(|line| line + "\n"))
            .collect::<Result<String, _>>()
            .map_err(io::Error::other)
            .and_then(|lines| fs::write(file, lines));
        if let Err(error) = written {
            eprintln!("error: could not write {}: {error}", file.display());
        } else {
            return true;
        }
    }
    for note in notes {
        eprintln!("{note}");
    }
    file.is_none()
}

/// the status `by` exits with for a program that ended with `status`: the program's own, or
/// for one a signal ended, 128 and the signal's number, as a shell reports it
pub(crate) fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return 128 + signal;
    }
    status.code().unwrap_or(1)
}

/// Write the runtime helpers into every place a staged module imports them
/// from.
///
/// One copy per package rather than one at the tree root: a distribution ships
/// packages, so a root module would either not be packaged at all or claim a
/// top-level name a second basedpython wheel overwrites on install.
/// [`by_stage::runtime`] is where that rule lives; this only puts the bytes
/// where it says.
///
/// Each copy also holds what the program's modules read of the classes of a stub, so that a module
/// says nothing of them itself, and whichever copy a test finds has read them.
fn stage_runtime(
    staging: &mut Staging,
    layout: &RuntimeLayout,
    requirements: &by_transforms::RuntimeRequirements,
) -> anyhow::Result<()> {
    let source = runtime_source(requirements);
    for relative in layout.files() {
        staging.write(&relative, None, &source)?;
    }
    Ok(())
}

/// the text of each copy of the runtime, holding what the modules of the build read of the classes
/// of a stub
fn runtime_source(requirements: &by_transforms::RuntimeRequirements) -> String {
    if requirements.told().is_empty() {
        by_transforms::runtime::SOURCE.to_owned()
    } else {
        format!(
            "{}\n{}\n",
            by_transforms::runtime::SOURCE,
            by_transforms::runtime::told_statement(requirements.told().values())
        )
    }
}

/// The python and basedpython files laid out below `directory` that the project sets
/// `analysis.truthy-exit-suppression` differently for than for itself, relative to `directory`
/// with `/` between their names. A `.by` source and the python made of it are two of them.
fn truthy_exit_exceptions(
    db: &ProjectDatabase,
    staging: &Staging,
    directory: &Path,
) -> Vec<String> {
    let project = db.project().settings(db).analysis().truthy_exit_suppression;
    let mut exceptions: Vec<String> = staging
        .laid_out()
        .filter_map(|(destination, source)| {
            let relative = destination.strip_prefix(directory).ok()?;
            let extension = relative.extension()?.to_str()?;
            if !matches!(extension, "py" | "pyi" | "by" | "byi") {
                return None;
            }
            let file = system_path_to_file(db, SystemPath::from_std_path(source)?).ok()?;
            let setting =
                ty_python_semantic::Db::analysis_settings(db, file).truthy_exit_suppression;
            (setting != project).then(|| portable(relative))
        })
        .collect();
    exceptions.sort();
    exceptions
}

/// Write the `by.typed` marker into every package the build ships.
///
/// The marker says three things to a project that installs this one, and all are
/// things nothing else can tell it. Its presence says the `.by` beside a module is
/// the authoritative surface, to be read in preference to the python it was
/// transpiled into — the same bargain `py.typed` strikes for inline annotations.
/// Its contents say which of this project's dependencies are part of its own
/// interface, which a `pyproject.toml` cannot, because nothing installs one. And they
/// say how its sources were lowered and its exit methods are read, naming the files
/// that differ from the rest.
///
/// Only the packages the project *ships* are marked, and they are read off what
/// was written rather than off the source layout — a `tests` package beside `src`
/// is neither shipped nor anybody else's business.
#[allow(clippy::print_stderr)]
fn stage_by_typed_markers(
    db: &ProjectDatabase,
    staging: &mut Staging,
    roots: &[PathBuf],
    root: &Path,
) -> anyhow::Result<()> {
    let analysis = db.project().settings(db).analysis();
    let exported = analysis.exported_dependencies.clone().unwrap_or_default();
    let packages = staged_packages(db, staging, roots, root);
    for directory in marked_directories(staging, &packages) {
        // written whether or not the `.by` sources went with it: the precedence claim is vacuous
        // without them, as there is nothing to prefer, but a python-only build still has
        // dependencies it hands out on purpose, and exit methods to say how to read
        let marker = ty_module_resolver::Marker::render(
            &exported,
            analysis.compatibility,
            analysis.truthy_exit_suppression,
            &truthy_exit_exceptions(db, staging, &directory),
        );
        staging.write(&directory.join(ty_module_resolver::BY_TYPED), None, &marker)?;
    }

    if !exported.is_empty() {
        eprintln!("exporting {}", exported.join(", "));
    }
    Ok(())
}

/// The dotted module name a file at `relative`, below a directory of `sys.path`, will be
/// imported under: that path with its separators turned into dots. `pkg/__init__.py` is the package `pkg` itself,
/// which is the name a class defined in it reports as its `__module__`.
///
/// A component need not be an identifier: `import` cannot spell `0001_initial`, and
/// `importlib.import_module("shop.migrations.0001_initial")` imports it all the same.
///
/// `Err` says why the path names no module an extension can be built for.
fn dotted_module_name(relative: &Path) -> Result<by_ir::ModuleName, NoExtension> {
    let mut components: Vec<&str> = Vec::new();
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(NoExtension::NoName);
        };
        components.push(name.to_str().ok_or(NoExtension::NoName)?);
    }
    let last = components.pop().ok_or(NoExtension::NoName)?;
    let stem = last
        .strip_suffix(".py")
        .or_else(|| last.strip_suffix(".by"))
        .unwrap_or(last);
    // a package's `__init__` is not a module beside the package, it *is* the
    // package — so a class written in it belongs to the package's own name
    let is_package = stem == "__init__";
    if !is_package {
        components.push(stem);
    }
    if components.is_empty() {
        return Err(NoExtension::RootInitializer);
    }
    if let Some(dotted) = components.iter().find(|component| component.contains('.')) {
        return Err(NoExtension::DotInName((*dotted).to_owned()));
    }
    let dotted = components.join(".");
    let name = if is_package {
        by_ir::ModuleName::package(dotted)
    } else {
        by_ir::ModuleName::new(dotted)
    };
    if name.init_symbol().is_none() {
        return Err(NoExtension::NoInitSymbol(name.last_component().to_owned()));
    }
    Ok(name)
}

/// Refuses `relative`, a source's path below its module root, where a directory in it is one
/// `import` cannot name.
///
/// The modules below such a directory import each other, relatively or with the directory on
/// `sys.path`, and the resolver follows none of it. How the compiler emits a class rests on
/// which others derive from it, so an extension built there could answer wrongly. A file with
/// such a name in a package that has none is reached by nothing but `importlib` and the
/// `__all__` of its package.
fn directories_import_names(relative: &Path) -> Result<(), NoExtension> {
    for directory in relative.parent().unwrap_or(Path::new("")) {
        let directory = directory.to_str().ok_or(NoExtension::NoName)?;
        if !is_identifier(directory) {
            return Err(NoExtension::DirectoryNoImportNames(directory.to_owned()));
        }
    }
    Ok(())
}

/// Why a source has no extension, which leaves it to its python.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NoExtension {
    /// Its path is not plain text below a directory python imports from.
    NoName,
    /// It is the `__init__` of a directory that is itself on `sys.path`, which is no package.
    RootInitializer,
    /// This file or directory has a `.` in its name, which python reads as the package before
    /// it and the module after it.
    DotInName(String),
    /// It is below this directory, which no `import` can name.
    DirectoryNoImportNames(String),
    /// Python looks up an init function named after this module, and C cannot spell the name.
    NoInitSymbol(String),
}

impl std::fmt::Display for NoExtension {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoName => f.write_str("its path names no module"),
            Self::RootInitializer => f.write_str(
                "it is the `__init__` of a directory python imports from, which is no package",
            ),
            Self::DotInName(name) => write!(
                f,
                "python reads the `.` in `{name}` as the end of a package's name, \
                 so no import reaches it"
            ),
            Self::DirectoryNoImportNames(name) => write!(
                f,
                "no `import` can name the directory `{name}`, \
                 so how the modules below it use each other is not known"
            ),
            Self::NoInitSymbol(name) => write!(
                f,
                "python looks for a function named after the module in its extension, \
                 and C has no way to spell `{name}` in one"
            ),
        }
    }
}

/// The dotted module name `file` is imported under, as the project resolves it.
///
/// The resolver is what knows this, and nothing simpler will do: it accounts for
/// the search paths (`src/pkg/m.py` in a src-layout project is `pkg.m`, not
/// `src.pkg.m`), for a `pkg/__init__.py` whose module is `pkg`, and for a
/// namespace package, which a walk looking for `__init__.py` would stop short of.
///
/// `None` for a file `import` reaches under no name: one no search path holds, one with a
/// component in its path that is no identifier, and one another module is found ahead of.
/// Its path still names it — see [`compiled_module`].
fn resolved_module_name(db: &ProjectDatabase, file: ruff_db::files::File) -> Option<String> {
    let program_file = ty_python_semantic::Db::program_file(db, file);
    let module = ty_module_resolver::file_to_module(db, program_file.resolver_file(db))?;
    Some(module.name(db).to_string())
}

/// The name a source is compiled under, and the directory of the output tree its artefacts are
/// laid out below: together they are the path of the source's own python, `python`, less its
/// extension, so that python finds the extension wherever it finds the python.
///
/// `root` is the directory of the tree the source's module root is laid out at, and `resolved`
/// the name the project resolves the source to.
///
/// The *dotted* name because it is what the emitted types carry: cpython reads a
/// class's `__module__` off the front of its `tp_name`, so a class in
/// `tkinter/m.py` compiled as plain `m` reports a module nothing can look up —
/// and `dataclasses` does exactly that lookup.
///
/// The resolver names nothing `import` cannot spell and nothing another module is found ahead
/// of, and the path names those: `shop/migrations/0001_initial.py` is
/// `shop.migrations.0001_initial`, as `importlib.import_module` has it.
///
/// Only the file itself may have such a name — see [`directories_import_names`].
fn compiled_module(
    resolved: Option<&str>,
    root: &Path,
    python: &Path,
) -> Result<(by_ir::ModuleName, PathBuf), NoExtension> {
    let below_root = python.strip_prefix(root).unwrap_or(python);
    directories_import_names(below_root)?;
    if let Some(resolved) = resolved {
        let name = if python.file_stem() == Some(OsStr::new("__init__")) {
            by_ir::ModuleName::package(resolved)
        } else {
            by_ir::ModuleName::new(resolved)
        };
        let below = name.relative_path(".py");
        if python.ends_with(&below) {
            let directory = python
                .ancestors()
                .nth(below.components().count())
                .unwrap_or(Path::new(""));
            return Ok((name, directory.to_path_buf()));
        }
    }
    Ok((dotted_module_name(below_root)?, root.to_path_buf()))
}

/// says on standard error which of the `--source-root` directories `roots`, a relative one taken
/// from `cwd`, is no directory, and so is skipped: a command other than `by check` sets up no log
/// that the checker's own warning would reach, and a mistyped root would otherwise resolve nothing
/// without a word
#[expect(clippy::print_stderr)]
fn warn_of_missing_source_roots(roots: &[SystemPathBuf], cwd: &SystemPath) {
    for root in roots {
        let path = SystemPath::absolute(root, cwd);
        if !path.as_std_path().is_dir() {
            eprintln!("warning: skipping source root `{root}`, which is no directory");
        }
    }
}

/// the sources of `handles` `by compile` builds an extension of: every one but a stub
///
/// a stub is no module python imports, so it never is one. the tree still writes a `.byi`, as the
/// `.pyi` beside the module it describes, and checks it as it checks any other source
fn compile_targets<'a>(
    db: &'a ProjectDatabase,
    handles: &'a [(PathBuf, ruff_db::files::File)],
) -> impl Iterator<Item = &'a (PathBuf, ruff_db::files::File)> {
    handles.iter().filter(|(_, file)| !file.is_stub(db))
}

/// The python version a brand new project should target.
///
/// The environment it will be developed in is the right answer when there is
/// one: the version the checker targets, the version the transpiler emits for,
/// and the version that runs the result should be one version rather than three.
/// A project being created usually has no environment yet, though, and the bare
/// `python3` that turns up on `PATH` instead is whatever the operating system
/// shipped years ago. Pinning a new project to that is how a project ends up
/// targeting 3.9 for its whole life without anyone choosing to.
pub(crate) fn default_project_python_version() -> PythonVersion {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    // `by init` runs before there is a project to resolve, so a failure here is
    // the ordinary case rather than a problem
    let Ok(project) = ResolvedProject::discover(&cwd, &[]) else {
        return latest_python_version();
    };
    let Ok(interpreter) = discover_interpreter(None, project.metadata()) else {
        return latest_python_version();
    };
    if interpreter.is_from_path {
        return latest_python_version();
    }
    probe_interpreter(&interpreter.path)
        .map_or_else(|_| Config::default().min_version, |probe| probe.version)
}

/// The newest python this release can emit for.
fn latest_python_version() -> PythonVersion {
    ruff_python_ast::PythonVersion::latest()
        .to_string()
        .parse()
        .unwrap_or_else(|_| Config::default().min_version)
}

/// A project, resolved once.
///
/// Discovery walks up from the working directory reading configuration, and
/// every answer taken from it — where the root is, which environment the project
/// declares, which python it targets — has to be the same answer. Resolving it
/// per question was not only repeated work: the copies disagreed about failure,
/// one falling back to the working directory where another gave up.
pub(crate) struct ResolvedProject {
    root: PathBuf,
    /// what every database the command builds of the project is built from
    pub(crate) discovered: DiscoveredProject,
    /// every layer of the project's configuration merged, the user-level one among them, as
    /// the checker reads them
    options: Options,
}

impl ResolvedProject {
    /// the project around `start`, with the source roots `source_roots`, a relative one taken
    /// from the working directory, see [`DiscoveredProject::with_source_roots`]
    pub(crate) fn discover(start: &Path, source_roots: &[SystemPathBuf]) -> anyhow::Result<Self> {
        let cwd = std::env::current_dir().context("failed to get current directory")?;
        let cwd = SystemPath::from_std_path(&cwd)
            .with_context(|| format!("non-utf8 path: {}", cwd.display()))?;
        warn_of_missing_source_roots(source_roots, cwd);
        let discovered = DiscoveredProject::discover(start)?.with_source_roots(source_roots, cwd);
        let root = PathBuf::from(discovered.root().as_str());
        let options = discovered.metadata().to_merged_options().options().clone();
        Ok(Self {
            root,
            discovered,
            options,
        })
    }

    fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn metadata(&self) -> &ProjectMetadata {
        self.discovered.metadata()
    }

    /// Whether this project writes its python for other python tools to read, for a source
    /// that is no file: a file's own settings say it for a typed transpile.
    fn compatibility(&self) -> bool {
        self.metadata()
            .options()
            .lowering
            .as_ref()
            .and_then(|lowering| lowering.compatibility.as_deref().copied())
            .unwrap_or(false)
    }

    /// How this project spells a float or complex literal type in the python it
    /// emits.
    fn float_literals(&self) -> by_transforms::FloatLiteralLowering {
        by_stage::emit::float_literal_lowering(&self.options)
    }

    /// What the project's `compile` options ask of a native build.
    ///
    /// Destructured, so an option added to the group and never carried across is a
    /// compile error here rather than a setting that silently does nothing.
    fn apply_compile_options(&self, options: &mut by_build::Options) {
        let Some(ty_project::metadata::options::CompileOptions {
            follow_recursion_limit,
            bind_functions_early,
        }) = self.options.compile.as_ref()
        else {
            return;
        };
        if let Some(follow) = follow_recursion_limit {
            options.follow_recursion_limit = *follow;
        }
        if let Some(early) = bind_functions_early {
            options.bind_functions_early = *early;
        }
    }

    /// The python version the emitted code must run on: the one the project
    /// configures (`environment.python-version`, else the `requires-python` lower
    /// bound), so the checker and the emitter agree about which python this
    /// project targets.
    /// The python version the project *declares* it targets, if it declares one.
    ///
    /// Distinct from [`Self::python_version`], which fills in a default when the
    /// project says nothing. A default is not a declaration, and treating it as
    /// one refuses to run every project without a `requires-python` on anything
    /// but the newest python there is — a thing nobody asked for, and a thing the
    /// author cannot act on.
    fn declared_python_version(&self) -> Option<PythonVersion> {
        let declared = self.options.environment.as_ref()?.python_version.as_ref()?;
        declared.to_string().parse().ok()
    }

    fn python_version(&self) -> PythonVersion {
        let Some(sys_root) = SystemPath::from_std_path(&self.root) else {
            return Config::default().min_version;
        };
        let system = OsSystem::new(sys_root);
        let db = ProjectDatabase::use_defaults(self.metadata().clone(), system);
        db.project()
            .program(&db)
            .python_version(&db)
            .to_string()
            .parse()
            .unwrap_or_else(|_| Config::default().min_version)
    }
}

/// the python `by run` runs a project's program on
pub(crate) struct RunEnvironment {
    pub(crate) interpreter: Interpreter,
    /// what the interpreter says of itself, or why it says nothing
    pub(crate) probe: anyhow::Result<Probed>,
}

impl RunEnvironment {
    /// the interpreter `python_flag`, a `--python`, names for `project`, or the one discovery finds
    pub(crate) fn discover(
        project: &ResolvedProject,
        python_flag: Option<&Path>,
    ) -> anyhow::Result<Self> {
        let interpreter = discover_interpreter(python_flag, project.metadata())?;
        let probe = probe_interpreter(&interpreter.path);
        Ok(Self { interpreter, probe })
    }

    /// the packages the program is checked against, those of the python it runs on, `None` for the
    /// environment the checker finds for the project itself
    ///
    /// several places can say which one that is, and the first whose packages are on python's
    /// `sys.path` is right: where the interpreter says it is; its `sys.prefix`, which several
    /// pythons can share, as one built into `/usr/local` does with debian's packages for another
    /// there; and where it was found, which a shim's place says nothing about, but homebrew's
    /// python has its packages beside its link on `PATH` alone. the packages of the user's own say
    /// nothing of a place, whether or not python searches them: uv links every python from
    /// `~/.local/bin`, beside `~/.local/lib`. they are named with the place where python has them on
    ///
    /// for the environment the checker finds for the project itself, and for a python on `PATH`
    /// that has no directory of packages, neither is named
    pub(crate) fn checked_against(&self) -> Option<CheckedAgainst> {
        let probe = self
            .probe
            .as_ref()
            .ok()
            .filter(|_| self.interpreter.is_unknown_to_checker)?;
        // where the interpreter was run, whose path can be relative
        let system =
            OsSystem::new(SystemPathBuf::from_path_buf(std::env::current_dir().ok()?).ok()?);
        let packages = |path: &SystemPath| {
            PythonEnvironment::new(path, SysPrefixPathOrigin::PythonCliFlag, &system)
                .and_then(|environment| environment.site_packages_paths(&system))
                .ok()
        };
        let canonical = |path: &SystemPath| {
            system
                .canonicalize_path(path)
                .unwrap_or_else(|_| path.to_path_buf())
        };
        let searched: FxHashSet<_> = probe.path.iter().map(|path| canonical(path)).collect();
        let user_site = probe.user_site.as_deref().map(canonical);
        let named = system
            .which(&self.interpreter.path)
            .ok()
            .filter(|path| system.is_file(path));
        let executable = probe
            .executable
            .as_deref()
            .and_then(SystemPath::from_std_path);
        let found = executable
            .into_iter()
            .chain([&*probe.prefix])
            .chain(named.as_deref())
            .find(|path| {
                packages(path).is_some_and(|packages| {
                    packages
                        .into_iter()
                        .map(|it| canonical(&it))
                        .any(|it| searched.contains(&it) && user_site.as_ref() != Some(&it))
                })
            })
            // one that was named is said to have no packages. one that was not can do without
            .or_else(|| {
                (!self.interpreter.is_from_path || packages(&probe.prefix).is_some())
                    .then_some(&*probe.prefix)
            })?;
        // several pythons can share a prefix, so the one that runs is what says which is meant, where
        // the checker finds the same packages by it, or only those that this python searches
        let selects = |path: &SystemPath| {
            let environment =
                PythonEnvironment::new(path, SysPrefixPathOrigin::PythonCliFlag, &system).ok()?;
            let packages = environment
                .site_packages_paths(&system)
                .ok()
                .map(|packages| {
                    packages
                        .into_iter()
                        .map(|path| canonical(&path))
                        .collect::<Vec<_>>()
                });
            Some((canonical(environment.sys_prefix()), packages))
        };
        let interpreter = (found == &*probe.prefix)
            .then(|| selects(found))
            .flatten()
            .and_then(|(prefix, packages)| {
                let given: Vec<_> = executable.into_iter().chain(named.as_deref()).collect();
                // a link from outside the environment does not say which it is, where what it leads
                // to does
                let linked = given.iter().map(|path| canonical(path));
                given
                    .iter()
                    .map(|path| path.to_path_buf())
                    .chain(linked)
                    .find(|path| {
                        selects(path).is_some_and(|(its_prefix, its_packages)| {
                            its_prefix == prefix
                                && (its_packages == packages
                                    || its_packages.is_some_and(|packages| {
                                        packages.iter().any(|path| searched.contains(path))
                                    }))
                        })
                    })
            });
        let environment = interpreter.unwrap_or_else(|| found.to_path_buf());
        // as python spells it, and only where it searches it for its user. one that is searched for
        // another reason, as `PYTHONPATH` names it, is a directory whose `.pth` files it leaves alone
        let user_packages = probe
            .path
            .iter()
            .position(|path| probe.is_user_site_enabled && Some(canonical(path)) == user_site)
            .filter(|at| system.is_directory(&probe.path[*at]))
            .map(|at| {
                let before: FxHashSet<_> = probe.path[..at]
                    .iter()
                    .map(|path| canonical(path))
                    .collect();
                UserPackages {
                    directory: SystemPath::absolute(&probe.path[at], system.current_directory()),
                    after: packages(&environment)
                        .into_iter()
                        .flatten()
                        .filter(|path| before.contains(&canonical(path)))
                        .collect(),
                }
            });
        Some(CheckedAgainst {
            environment,
            user_packages,
        })
    }
}

/// what an interpreter says of itself, asked once
pub(crate) struct Probed {
    /// its `major.minor`, e.g. `3.9`, which `run` targets
    pub(crate) version: PythonVersion,
    /// its `sys.prefix`: the environment it runs in, as the checker takes one
    pub(crate) prefix: SystemPathBuf,
    /// its `sys.executable`, `None` when it does not know it
    pub(crate) executable: Option<PathBuf>,
    /// where the packages are that its user installed for themselves, whether or not it searches it
    user_site: Option<SystemPathBuf>,
    /// its `site.ENABLE_USER_SITE`: whether it has packages of its user on at all
    is_user_site_enabled: bool,
    /// its `sys.path`, but for the working directory
    path: Vec<SystemPathBuf>,
}

/// `python`'s version and the environment it runs in, or why it cannot be run or what it says
/// cannot be read
///
/// the environment is the one the interpreter reports rather than one derived from where its
/// file is, so an interpreter named by path and the same one found on `PATH` are checked
/// against one environment, a launcher script that runs another included
///
/// it imports `sys` alone, which is part of the interpreter, and asks `site` where python loaded
/// that as it started: any other module it could be asked to write its answer with is the project's
/// own where the project has one of that name
fn probe_interpreter(python: &str) -> anyhow::Result<Probed> {
    // around the answer: what else is on standard output is said by whatever starts the interpreter,
    // or by what it runs as it starts
    const MARK: &str = "\0by\0";
    // of a python 2 as well, whose version is then what is wrong with it
    const SCRIPT: &str = "import sys; getattr(sys.stdout, 'buffer', sys.stdout).write((\
        '\\0by\\0%d\\0%d\\0%s\\0%s\\0%s\\0%d\\0%s\\0by\\0' % (sys.version_info[0], sys.version_info[1], sys.prefix, \
        sys.executable or '', getattr(sys.modules.get('site'), 'USER_SITE', None) or '', \
        getattr(sys.modules.get('site'), 'ENABLE_USER_SITE', None) is True, \
        '\\0'.join(at for at in sys.path if isinstance(at, str)))\
        ).encode('utf-8', 'surrogateescape'))";
    let output = Command::new(python).arg("-c").arg(SCRIPT).output()?;
    anyhow::ensure!(
        output.status.success(),
        "it ended with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim_end()
    );
    let mark = |from: usize| {
        output.stdout[from..]
            .windows(MARK.len())
            .position(|window| window == MARK.as_bytes())
            .map(|at| from + at)
    };
    let answer = mark(0)
        .map(|at| at + MARK.len())
        .and_then(|start| Some(&output.stdout[start..mark(start)?]))
        .with_context(|| {
            format!(
                "it answered `{}`",
                String::from_utf8_lossy(&output.stdout).escape_debug()
            )
        })?;
    let mut parts = answer.split(|byte| *byte == 0).map(std::str::from_utf8);
    let mut said = || -> anyhow::Result<&str> {
        parts
            .next()
            .with_context(|| {
                format!(
                    "it answered `{}`",
                    String::from_utf8_lossy(answer).escape_debug()
                )
            })?
            .context("where it is installed is not unicode")
    };
    let version: (u8, u8) = (said()?.parse()?, said()?.parse()?);
    let prefix = SystemPathBuf::from(said()?);
    let executable = said()?;
    // what is not unicode names no directory that the checker could read
    let user_site = parts.next().and_then(Result::ok).unwrap_or_default();
    let is_user_site_enabled = parts.next().and_then(Result::ok) == Some("1");
    Ok(Probed {
        version: PythonVersion::from(version),
        prefix,
        executable: (!executable.is_empty()).then(|| PathBuf::from(executable)),
        user_site: (!user_site.is_empty()).then(|| SystemPathBuf::from(user_site)),
        is_user_site_enabled,
        path: parts
            .flatten()
            .filter(|path| !path.is_empty())
            .map(SystemPathBuf::from)
            .collect(),
    })
}

// ── build ────────────────────────────────────────────────────────────────────

#[allow(clippy::print_stderr)]
/// Recompute the slots of a set of edited files in a build tree that already
/// exists, and print them.
///
/// The command-line half of `by/transpileForBuild`, over the same implementation:
/// the language server answers this out of a database that is already warm,
/// which is what makes it fast enough for an editor, and this builds one first.
/// Two front ends, one operation — the bytes either produces have to be the bytes
/// the build itself would have written, and two implementations could not
/// promise that.
///
/// Prints JSON on stdout and writes nothing. A refusal is JSON too, and exits
/// non-zero: a caller in a script should be able to read `$?` rather than parse
/// to find out whether it got bytes.
#[allow(clippy::print_stdout)]
pub(crate) fn cmd_restage(
    build_directory: &Path,
    files: &[PathBuf],
    source_roots: &[SystemPathBuf],
) -> anyhow::Result<ExitStatus> {
    let cwd = std::env::current_dir().context("failed to get current directory")?;
    let files: Vec<PathBuf> = files
        .iter()
        .map(|file| {
            if file.is_absolute() {
                file.clone()
            } else {
                cwd.join(file)
            }
        })
        .collect();
    let system_cwd = SystemPath::from_std_path(&cwd)
        .with_context(|| format!("non-utf8 path: {}", cwd.display()))?;
    warn_of_missing_source_roots(source_roots, system_cwd);
    let project = DiscoveredProject::discover(&cwd)?.with_source_roots(source_roots, system_cwd);
    let (db, _, _, _) = build_project_db(&project, BY_SOURCES, Some(build_directory))?;

    let restaged = by_stage::restage::restage(&db, build_directory, &files)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&restaged)
            .context("could not render what the re-stage produced")?
    );
    Ok(match restaged {
        by_stage::restage::Restage::Ready(_) => ExitStatus::Success,
        by_stage::restage::Restage::Refused(_) => ExitStatus::Failure,
    })
}

/// transpile `files` again into the run directory `run` of a program `by run` runs,
/// and print what became of each, as json, a line of its own. a module refused, for not checking,
/// is a result rather than an error, and makes the exit status a failure
#[allow(clippy::print_stdout)]
pub(crate) fn cmd_retranspile(run: &Path, files: &[PathBuf]) -> anyhow::Result<ExitStatus> {
    let outcomes = by_stage::retranspile::retranspile(run, files)?;
    for outcome in &outcomes {
        print!("{}", outcome.render()?);
    }
    Ok(if outcomes.iter().any(Retranspile::is_refused) {
        ExitStatus::Failure
    } else {
        ExitStatus::Success
    })
}

/// print, on one line, the json `by`'s language server answers `initialize` with under
/// `experimental`: from the same table, so the two cannot say different things
#[expect(clippy::print_stdout)]
pub(crate) fn cmd_command_line_flags() -> anyhow::Result<ExitStatus> {
    println!(
        "{}",
        serde_json::to_string(&ty_server::command_line_capabilities())?
    );
    Ok(ExitStatus::Success)
}

#[expect(clippy::print_stderr)]
#[expect(
    clippy::too_many_arguments,
    reason = "each is an option of the command"
)]
pub(crate) fn cmd_build(
    min_version: Option<&str>,
    lowering: &LoweringArgs,
    out: Option<&Path>,
    print_manifest: bool,
    layout: Option<TreeLayout>,
    packaging: Option<PackagingEnvironment>,
    output_format: OutputFormat,
    source_roots: &[SystemPathBuf],
) -> anyhow::Result<ExitStatus> {
    let layout_of_tree = layout.unwrap_or_default();
    // a tree laid out as a wheel installs the project holds what its own roots do, as the wheel
    // `--wheels` builds does: a source root would put modules in it that no wheel ships
    if layout_of_tree == TreeLayout::Wheel && !source_roots.is_empty() {
        anyhow::bail!(
            "`--layout wheel` lays the project out as its wheel installs it, which holds no source \
             root: leave out `--source-root`, or name the directory in `environment.root`"
        );
    }
    let cwd = std::env::current_dir().context("failed to get current directory")?;
    let is_packaging = packaging.is_some();
    let mut project = ResolvedProject::discover(&cwd, source_roots)?;
    if let Some(environment) = packaging {
        project.discovered = project.discovered.packaged_in(environment);
    }
    let mut config = version_config(min_version, Some(&project))?;
    lowering.apply_for_build(&mut config, &project)?;
    let target = config.min_version.to_string();
    by_stage::stamps::fill_discovered(&mut config.stamps, &cwd, Some(&target));

    let out = output_dir(&cwd, out, &project);

    let (db, handles, rebuilder, root) =
        build_project_db(&project.discovered, BY_SOURCES, Some(&out))?;
    let file_count = handles.len();
    let roots = module_roots(&db, &root);
    // the build environment holds what the project declares it needs, and not what its tests do, so
    // packaging answers for the files that ship
    let shipped = is_packaging.then(|| shipped_sources(&db, &root, &roots, &handles));
    let mut staging = Staging::laid_out_as(&out, layout_of_tree, &db, &root);
    // `build/` outlives the build that wrote it — it is what a test runner, a
    // debugger or an editor plugin sees — so the sourcemap goes with it. this is
    // the directory where a `.by` really can be saved after the transpile, which
    // is what the digests beside the map are for
    let mut entries: Vec<TracebackEntry> = Vec::new();
    let mut requirements = by_transforms::RuntimeRequirements::default();
    let mut layout = RuntimeLayout::of_tree(staging.placement(), &root);
    let status = render_check_and_transpile(
        &db,
        &handles,
        output_format,
        &mut Emit {
            config: &config,
            gate: CheckGate::ParseErrorsOnly,
            answers_for: shipped.as_ref(),
            rebuilder: &rebuilder,
            requirements: &mut requirements,
            runtime: Some(&mut layout),
            roots: &roots,
            root: &root,
        },
        |emitted| {
            let relative = laid_out_transpile(layout_of_tree, &roots, &root, emitted.by_path);
            let entry = stage_module(&mut staging, &relative, emitted)?;
            if staging.holds(&relative) {
                eprintln!(
                    "{} -> {}",
                    emitted.by_path.display(),
                    entry.py_path.display()
                );
                entries.push(entry);
            }
            Ok(())
        },
    );
    // the sourcemap and the package markers describe the tree that was written,
    // so they are staged whether or not something was reported — a `build/` a
    // debugger cannot read is worse than one built from a partial check
    RestOfTree {
        db: &db,
        root: &root,
        roots: &roots,
        layout: &layout,
        requirements: &requirements,
        entries: &entries,
        config: &config,
        compiled: false,
    }
    .stage(&mut staging)?;
    if print_manifest {
        print_build_manifest(&db, &staging, &roots, &root, &requirements)?;
    }
    if !matches!(status, Ok(ExitStatus::Success)) {
        staging.withdraw_launcher();
    }
    staging.finish(&db, &root)?;

    let status = status?;
    if !matches!(status, ExitStatus::Success) {
        return Ok(status);
    }
    eprintln!("\nbuild complete ({file_count} files)");
    Ok(ExitStatus::Success)
}

/// everything of a tree but the modules written into it, which `by build` and `by compile` write
/// the same: the files carried over, the initializers, the runtime, the markers, what starts a
/// program from it, and the record of it, which an editable install imports from
struct RestOfTree<'a> {
    db: &'a ProjectDatabase,
    root: &'a Path,
    roots: &'a [PathBuf],
    layout: &'a RuntimeLayout,
    requirements: &'a by_transforms::RuntimeRequirements,
    entries: &'a [TracebackEntry],
    config: &'a Config,
    /// whether the tree holds modules compiled to native extensions
    compiled: bool,
}

impl RestOfTree<'_> {
    fn stage(self, staging: &mut Staging) -> anyhow::Result<()> {
        let Self {
            db,
            root,
            roots,
            layout,
            requirements,
            entries,
            config,
            compiled,
        } = self;
        stage_verbatim(db, root, roots, staging)?;
        stage_package_initializers(db, staging)?;
        stage_runtime(staging, layout, requirements)?;
        stage_by_typed_markers(db, staging, roots, root)?;
        let search_path = stage_tree_start(db, staging, root)?;
        // a tree laid out by module is not started through anything of by's: it is imported, or
        // run as python runs any module. a mirror is started through its launcher
        let launcher = launcher_of(staging.layout());
        write_sourcemap_module(
            staging,
            entries,
            &OwnCode {
                launcher: launcher.clone(),
                files: layout.files().chain(launcher).collect(),
            },
        )?;
        // the tree outlives the command that wrote it and is what a debugger, a test runner or an
        // editor plugin later reads, so it carries the same record a `run` tree does. no entry
        // module: neither command is pointed at one
        stage_build_record(
            staging,
            &BuildRecord::new(root, roots, compiled, layout, config)?
                .with_search_path(search_path)
                .with_installs(installs(&staged_packages(db, staging, roots, root))),
        )
    }
}

/// what a program started from the tree `staging` lays out is given on `sys.path`, and, for a
/// mirror, the launcher that gives it to it, of the project `db` holds, rooted at `root`
fn stage_tree_start(
    db: &ProjectDatabase,
    staging: &mut Staging,
    root: &Path,
) -> anyhow::Result<SearchPathRecord> {
    match staging.layout() {
        TreeLayout::Wheel => Ok(SearchPathRecord {
            extra: Vec::new(),
            roots: vec![".".to_owned()],
        }),
        TreeLayout::Mirror => {
            let search_path = by_stage::launch::mirror_search_path(db, root);
            let main = by_stage::run_module::configured_main(db);
            by_stage::launch::stage_launcher(staging, &search_path, main.as_deref())?;
            Ok(search_path)
        }
    }
}

/// the launcher of a tree laid out as `layout` says, relative to it: a mirror's
fn launcher_of(layout: TreeLayout) -> Option<PathBuf> {
    (layout == TreeLayout::Mirror).then(|| PathBuf::from(by_stage::launch::BY_LAUNCH_FILENAME))
}

/// Report what the build read and what it produced, as `<kind> <value>` lines.
///
/// Two questions, both of which only the build can answer: which files this
/// project is made of — a source distribution has to carry exactly those, since
/// they are what rebuilds into the same wheel — and which top-level packages came
/// out. Answering them here rather than in the packaging layer keeps one answer
/// to "what is this project", instead of a second one that has to be kept in step.
#[allow(clippy::print_stdout)]
fn print_build_manifest(
    db: &ProjectDatabase,
    staging: &Staging,
    roots: &[PathBuf],
    root: &Path,
    requirements: &by_transforms::RuntimeRequirements,
) -> anyhow::Result<()> {
    use std::io::Write as _;

    let mut stdout = io::stdout().lock();
    for input in staging.inputs() {
        let relative = input.strip_prefix(root).unwrap_or(input);
        writeln!(stdout, "input {}", relative.display())?;
    }
    for (destination, source) in staging.laid_out() {
        let portable: Vec<_> = destination
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect();
        let placed = serde_json::json!({
            "destination": portable.join("/"),
            "source": source.strip_prefix(root).unwrap_or(source),
        });
        writeln!(stdout, "laid-out {placed}")?;
    }
    for package in staged_packages(db, staging, roots, root) {
        match package.kind {
            PackageKind::Regular => writeln!(stdout, "package {}", package.name)?,
            PackageKind::Namespace => writeln!(stdout, "namespace-package {}", package.name)?,
        }
    }
    // lowering for an older python can put a name in the output that only
    // `typing_extensions` has there. nothing in the source says so, so nothing
    // but the build can
    for specifier in requirements.specifiers() {
        writeln!(stdout, "requires {specifier}")?;
    }
    Ok(())
}

/// Where a command that writes the build tree writes it: `out` when it was given, against the
/// working directory it was typed in; otherwise the project's own build directory, wherever in the
/// project the command runs.
///
/// The default is the project's for the reason the sources are: `by build` in `tests/` builds the
/// whole project, and writing that into `tests/build` put a second tree where nothing looks for
/// it — not the language server's `by/buildOutput`, which names one build directory per project,
/// and not the next `by build` run from the root. [`by_stage::layout::default_build_directory`] is
/// the one answer both of them read.
fn output_dir(cwd: &Path, out: Option<&Path>, project: &ResolvedProject) -> PathBuf {
    match out {
        Some(out) => settled_output_dir(cwd, out),
        None => settled_output_dir(
            cwd,
            &by_stage::layout::default_build_directory(project.root()),
        ),
    }
}

/// Where a build's output goes, settled before the project is read.
///
/// It is the one directory the project must not be read *from*: it holds a copy
/// of every source the build is about to write, so a second build that walked it
/// would take its own output for more of the project. Canonical, because the
/// paths it is compared against are.
///
/// Nothing is created here. An output directory conjured before the command has
/// anything to put in it outlives every way the command can fail early, and a
/// project that has just been told it has no sources should not be left holding
/// an empty `build/` it did not ask for. A directory that does not exist yet
/// cannot be canonicalized, so its parent is, which answers the same question:
/// two paths naming this directory compare equal.
fn settled_output_dir(cwd: &Path, out: &Path) -> PathBuf {
    let out = cwd.join(out);
    if let Ok(canonical) = dunce::canonicalize(&out) {
        return canonical;
    }
    match (out.parent(), out.file_name()) {
        (Some(parent), Some(name)) => match dunce::canonicalize(parent) {
            Ok(canonical) => canonical.join(name),
            Err(_) => out,
        },
        _ => out,
    }
}

// ── compile ─────────────────────────────────────────────────────────────────

/// How `by compile` was invoked.
#[derive(Debug, Clone, Default)]
pub(crate) struct CompileFlags {
    /// `--source-root`: directories the project's modules resolve from besides its own
    pub(crate) source_roots: Vec<SystemPathBuf>,
    pub(crate) verbose: bool,
    pub(crate) emit_c_only: bool,
    pub(crate) annotate: bool,
    pub(crate) output_format: OutputFormat,
    pub(crate) lowering: LoweringArgs,
    pub(crate) options: by_build::Options,
}

#[allow(clippy::print_stderr)]
/// Compile `.by` and `.py` files to native extension modules.
///
/// Every function the compiler declines is reported rather than silently
/// dropped: the count of declines is the honest measure of how much of a project
/// actually runs natively, so it is never hidden.
pub(crate) fn cmd_compile(
    files: &[PathBuf],
    output: Option<&Path>,
    flags: CompileFlags,
) -> anyhow::Result<ExitStatus> {
    let CompileFlags {
        source_roots,
        verbose,
        emit_c_only,
        annotate,
        output_format,
        lowering,
        mut options,
    } = flags;
    options.annotate = options.annotate || annotate;
    // a declined function runs from the transpiled fallback, so it has to be
    // transpiled with the same options as the python this writes beside the
    // extension — otherwise the two check different things
    let cwd = std::env::current_dir().context("failed to get current directory")?;
    let project = ResolvedProject::discover(&cwd, &source_roots)?;
    let mut fallback = Config::default();
    lowering.apply_for_build(&mut fallback, &project)?;
    // no target python: `by_build` transpiles the interpreted twin for whatever
    // interpreter the toolchain turns out to be, replacing this config's version
    // as it goes — so naming one here would stamp a python the output was not
    // lowered for. a program that wants `PYTHON_VERSION` under `by compile` has
    // to say which, and gets told so rather than told the wrong one
    by_stage::stamps::fill_discovered(&mut fallback.stamps, &cwd, None);
    options.fallback = Some(fallback);
    // the python this writes into the tree is `by build`'s python, derived the
    // way `build` derives it: from the version the *project* declares.
    //
    // it must not come from the interpreter the extensions are built against.
    // the two commands share an output directory, so the module `build` writes
    // and the module `compile` writes are the same file — and a project that
    // declares `>=3.9` would get a tree lowered for 3.9 or for 3.13 depending on
    // which command ran last. `build/` is also where an editable install points,
    // so the losing half of that is code the project says it supports and no
    // longer runs on
    let mut tree_config = version_config(None, Some(&project))?;
    lowering.apply_for_build(&mut tree_config, &project)?;
    let target = tree_config.min_version.to_string();
    by_stage::stamps::fill_discovered(&mut tree_config.stamps, &cwd, Some(&target));
    let sources: Vec<PathBuf> = if files.is_empty() {
        compilable_files(&cwd)
    } else {
        files.to_vec()
    };
    if sources.is_empty() {
        eprintln!("no .by or .py files found");
        return Ok(ExitStatus::Success);
    }

    // the same interpreter `by run` picks, resolved the same way: an extension
    // built against one abi is unimportable by another, and `by run --compiled`
    // imports what this wrote
    project.apply_compile_options(&mut options);
    let python = discover_interpreter(None, project.metadata())?.path;
    // see the note on the other `probe` call: its own errors are self-describing, and the
    // context that used to sit here misreported a version refusal as a missing header
    let toolchain = by_build::Toolchain::probe(&python)?;

    let out_dir = output_dir(&cwd, output, &project);
    let mut compiled = 0usize;
    let mut declined_total = 0usize;

    // one database for the whole project, which is what the output tree is written from: every
    // module of it reaches the tree, as `by build` would write it
    let (db, claimed, rebuilder, root) =
        build_project_db(&project.discovered, COMPILABLE_SOURCES, Some(&out_dir))?;

    // the output tree. `by_build` lays the artefacts out itself, so they are
    // recorded rather than written through this — but they belong in the same
    // manifest as everything else, or nothing ever takes a stale one back
    let layout_of_tree = TreeLayout::default();
    let mut staging = Staging::laid_out_as(&out_dir, layout_of_tree, &db, &root);

    // only the files that were *asked for* are checked and emitted. compiling the
    // project regardless of the arguments is not a harmless superset: it costs every
    // other module's build time, it fails the command for a diagnostic in a file nobody
    // named, and — because the argument is ignored rather than rejected — it silently
    // compiles a file beside the one under test, which has already invalidated one
    // delta-debugging run here
    let requested: Vec<PathBuf> = sources
        .iter()
        .map(|source| {
            if source.is_absolute() {
                source.clone()
            } else {
                cwd.join(source)
            }
        })
        .map(|source| dunce::canonicalize(&source).unwrap_or(source))
        .collect();
    let handles: Vec<_> = claimed
        .iter()
        .filter(|(path, _)| {
            files.is_empty()
                || requested.iter().any(|wanted| {
                    *wanted == **path || dunce::canonicalize(path).is_ok_and(|p| p == *wanted)
                })
        })
        .cloned()
        .collect();
    if handles.is_empty() {
        eprintln!("no .by or .py files found");
        return Ok(ExitStatus::Success);
    }

    // every `.by` source is checked by the transpile that writes the tree below, against the
    // whole-project database, as `by build` checks it. the rest are this command's to check,
    // and named ones are checked and lowered against databases that claim the named files and
    // nothing else, as `by check <files>` claims its arguments. the rest of the project still
    // resolves, so a type imported from a sibling is that type rather than a gradual one
    // (`--no-any` would fail on that noise), but the checker runs a sibling's lints only in a
    // file the project claims, and those read further code of their own: through the
    // whole-project database, compiling one module of a large unannotated project checked most
    // of it
    let is_by_source = |path: &Path| {
        path.extension()
            .and_then(OsStr::to_str)
            .is_some_and(|extension| BY_SOURCES.contains(&extension))
    };
    let named: Option<Vec<PathBuf>> =
        (!files.is_empty()).then(|| handles.iter().map(|(path, _)| path.clone()).collect());
    let checking = named
        .as_deref()
        .filter(|named| named.iter().any(|path| !is_by_source(path)))
        .map(|named| {
            build_project_db_for(
                &project.discovered,
                COMPILABLE_SOURCES,
                Some(&out_dir),
                None,
                None,
                Some(named),
            )
        })
        .transpose()?;
    let (check_db, checked): (&ProjectDatabase, &[(PathBuf, ruff_db::files::File)]) =
        match &checking {
            Some((check_db, checked, _, _)) => (check_db, checked),
            None => (&db, &handles),
        };
    // the native modules are lowered at the version of the interpreter they are built for. the
    // check is at the project's version, which is what the tree's python is written for; a
    // `sys.version_info` test analysed there settles which branch binds a name as the
    // interpreter importing the extension never does, and the module then lays the value out as
    // that branch binds it
    let analysed_at = by_build::analysis_version(&options, Some(&toolchain));
    let (lowering_db, lowering_files, _, _) = build_project_db_for(
        &project.discovered,
        COMPILABLE_SOURCES,
        Some(&out_dir),
        None,
        Some(analysed_at),
        named.as_deref(),
    )?;
    let lowering_files: HashMap<PathBuf, ruff_db::files::File> =
        lowering_files.into_iter().collect();

    // a source with nothing to lower blocks, the way it does for `build` and
    // `transpile` — it could not be parsed, or could not be read at all. a *type*
    // diagnostic is advisory: many valid basedpython type forms still read as errors
    // to ty, and the compiler degrades to the object protocol rather than being
    // wrong about them
    let mut checked_here: Vec<Diagnostic> = Vec::new();
    let mut blocked = false;
    for (_, file) in checked.iter().filter(|(path, _)| !is_by_source(path)) {
        let found = reported_by_check(check_db, *file);
        if found.iter().any(is_unusable_source) {
            blocked = true;
        }
        checked_here.extend(found);
    }
    // what the tree's transpile reports of a `.by` source, asked for before anything is
    // written so that one with nothing to lower stops the command. the transpile reads this
    // check back from the database rather than repeating it, and reports it itself
    let mut checked_in_tree: Vec<Diagnostic> = Vec::new();
    for (_, file) in handles.iter().filter(|(path, _)| is_by_source(path)) {
        let found = reported_by_check(&db, *file);
        if found.iter().any(is_unusable_source) {
            blocked = true;
        }
        checked_in_tree.extend(found);
    }
    let mut reports = Reports::new(&db, output_format);
    if blocked {
        let mut found = reports.moved_from(check_db, checked_here)?;
        found.extend(checked_in_tree);
        reports.report(found)?;
        reports.finish()?;
        return Ok(ExitStatus::Failure);
    }

    // `compile` writes a superset of what `build` writes: the whole project as
    // importable python, and native extensions for the modules that were asked
    // for. two things follow from it, and neither is optional.
    //
    // the tree is a program rather than a heap of artefacts — a module nobody
    // named still imports, from the python `by build` would have written, so
    // `by compile one.by` no longer produces a tree that can import `one` and
    // nothing else written in basedpython.
    //
    // and the manifest becomes sound. `finish` deletes what the last run wrote
    // and this one did not, which is only a correct thing to do when this run
    // authored the whole tree. while `compile` wrote artefacts alone, it deleted
    // the sourcemap and build record a `by build` into the same directory had
    // left — and `by restage` then refused that tree, which took the language
    // server's re-stage down with it
    let roots = module_roots(&db, &root);
    let transpilable: Vec<(PathBuf, ruff_db::files::File)> = claimed
        .iter()
        .filter(|(path, _)| is_by_source(path))
        .cloned()
        .collect();
    let mut entries: Vec<TracebackEntry> = Vec::new();
    let mut requirements = by_transforms::RuntimeRequirements::default();
    let mut layout = RuntimeLayout::of_tree(staging.placement(), &root);
    let emitted = by_stage::emit::check_and_transpile(
        &db,
        &transpilable,
        &mut Emit {
            config: &tree_config,
            gate: CheckGate::ParseErrorsOnly,
            answers_for: None,
            rebuilder: &rebuilder,
            requirements: &mut requirements,
            runtime: Some(&mut layout),
            roots: &roots,
            root: &root,
        },
        |emitted| {
            let relative = laid_out_transpile(layout_of_tree, &roots, &root, emitted.by_path);
            entries.push(stage_module(&mut staging, &relative, emitted)?);
            Ok(())
        },
    );
    let transpiled = reports
        .moved_from(check_db, checked_here)
        .and_then(|mut found| {
            if let Ok(emitted) = &emitted {
                found.extend(emitted.diagnostics.iter().cloned());
            }
            reports.report(found)
        })
        .and(emitted)
        .map(|emitted| transpile_status(&emitted));

    // what each source will be compiled as, worked out before anything is written:
    // two sources that land on the same artefact used to leave only the second, and
    // nothing said so
    let mut planned: Vec<(&(PathBuf, ruff_db::files::File), by_ir::ModuleName, PathBuf)> =
        Vec::with_capacity(handles.len());
    let mut claimed: HashMap<PathBuf, &Path> = HashMap::new();
    for handle in compile_targets(&db, &handles) {
        let (path, file) = handle;
        let compiled = compiled_module(
            resolved_module_name(&db, *file).as_deref(),
            &by_stage::staging::laid_out_root(layout_of_tree, &roots, &root, path),
            &laid_out_transpile(layout_of_tree, &roots, &root, path),
        );
        let (name, directory) = match compiled {
            Ok(compiled) => compiled,
            Err(reason) => {
                eprintln!("skipping {}: {reason}", path.display());
                continue;
            }
        };
        // keyed on the artefact rather than on the name, because the artefact is
        // what would be overwritten: a `m.by` and a `m.py` beside it are one module
        let artifact = directory.join(name.relative_path(""));
        if let Some(first) = claimed.insert(artifact, path.as_path()) {
            anyhow::bail!(
                "`{}` and `{}` would both be compiled as the module `{}`, \
                 and the second would replace the first's artifact",
                first.display(),
                path.display(),
                name.dotted()
            );
        }
        planned.push((handle, name, directory));
    }

    // the tree is finished whatever happens in here, so a run that gives up
    // half way still leaves a manifest describing what is actually on disk. a
    // manifest left describing the run before it would have the *next* run prune
    // against a tree that no longer exists
    let compiling: anyhow::Result<()> = 'compiling: {
        // `by_build` writes each artifact before it is recorded, so the tree is marked first
        if let Err(error) = staging.mark_as_output() {
            break 'compiling Err(error);
        }
        for ((path, file), name, directory) in planned {
            let source = match fs::read_to_string(path)
                .with_context(|| format!("could not read {}", path.display()))
            {
                Ok(source) => source,
                Err(error) => break 'compiling Err(error),
            };

            let Some(&lowered_file) = lowering_files.get(path) else {
                break 'compiling Err(anyhow::anyhow!(
                    "{} is not in the project analysed at python {analysed_at}",
                    path.display()
                ));
            };
            let program_file = ty_python_semantic::Db::program_file(&*lowering_db, lowered_file);
            let parsed = ruff_db::parsed::parsed_module(
                &*lowering_db,
                program_file.python_file(&*lowering_db),
            )
            .load(&*lowering_db);
            let model = ty_python_semantic::LoweringModel::new(&*lowering_db, program_file);
            // a `.py` source needs no transpiling to be its own interpreted fallback
            let mut options = options.clone();
            if path.extension().is_some_and(|x| x == "py") {
                options.language = by_irbuild::Language::Python;
            }
            // the fallback is transpiled from source alone, so it is told what the file's
            // settings say a typed transpile would read from them
            if let Some(fallback) = options.fallback.as_mut() {
                fallback.compatibility =
                    ty_python_semantic::Db::analysis_settings(&*db, *file).compatibility;
            }
            let mut lowered = by_irbuild::build_module(
                &*lowering_db,
                &model.program_environment(),
                &model,
                parsed.suite(),
                name,
                options.lowering(),
            );
            // the real path, so a `#line` in the generated C resolves for a debugger
            let absolute = dunce::canonicalize(path).unwrap_or_else(|_| path.clone());
            lowered.lines = Some(by_ir::function::LineTable::new(
                absolute.display().to_string(),
                &source,
            ));

            let module_out = out_dir.join(directory);
            let built = match if emit_c_only {
                by_build::emit_lowered(lowered, &source, Some(&toolchain), &module_out, &options)
            } else {
                by_build::build_lowered(lowered, &source, &toolchain, &module_out, &options)
                    .inspect(|built| {
                        if let Some(extension) = &built.artifact.extension {
                            eprintln!("{} -> {}", path.display(), extension.display());
                        }
                    })
            }
            .with_context(|| format!("could not compile {}", path.display()))
            {
                Ok(built) => built,
                Err(error) => break 'compiling Err(error),
            };

            // exactly what `by_build` says it wrote — no guessing at names, and no
            // asking the file system, which cannot tell an artefact this run
            // produced from one a previous run left
            for produced in [&built.artifact.source, &built.artifact.header]
                .into_iter()
                .chain(built.artifact.extension.as_ref())
                .chain(built.artifact.record.as_ref())
                .chain(built.artifact.annotation.as_ref())
            {
                if let Ok(relative) = produced.strip_prefix(&out_dir)
                    && let Err(error) = staging.record(relative, path)
                {
                    break 'compiling Err(error);
                }
            }
            if let Some(annotation) = &built.artifact.annotation {
                eprintln!("  annotated {}", annotation.display());
            }
            declined_total += built.declined.len();
            if verbose {
                // a decline is the compiler's report on the code it did *not* take,
                // so it points at that code the way every other diagnostic does
                let diagnostics: Vec<Diagnostic> = built
                    .declined
                    .iter()
                    .map(|declined| declined_diagnostic(*file, declined))
                    .collect();
                if let Err(error) = reports.report(diagnostics) {
                    break 'compiling Err(error);
                }
            }
            compiled += 1;
        }

        // the rest of the project: the data a module reads relative to itself,
        // the hand-written `.py` beside it, the markers and the record that let a
        // tool read the tree back. the same calls `build` makes, in the same
        // order, because this is the same tree.
        //
        // inside the block with the compile, because each of these can fail and
        // the tree has to be finished either way — `stage_verbatim` in particular
        // is where a file the project keeps on top of an artefact is reported,
        // which is a failure this change deliberately introduced
        //
        // whether the tree actually *holds* extensions is the question a
        // reader of the record is asking — `--emit-c-only` writes the generated C
        // and stops, so its tree is as replaceable one file at a time as a
        // `by build`'s. the generated `.c` beside it is then a description of the
        // source at the time it was written, and a later re-stage does not
        // regenerate it; nothing loads it, so the two are allowed to drift
        if let Err(error) = (RestOfTree {
            db: &db,
            root: &root,
            roots: &roots,
            layout: &layout,
            requirements: &requirements,
            entries: &entries,
            config: &tree_config,
            compiled: !emit_c_only && compiled > 0,
        })
        .stage(&mut staging)
        {
            break 'compiling Err(error);
        }
        Ok(())
    };
    let reported = reports.finish();

    // whatever happened above, the manifest is brought into line with what is
    // actually on disk. a manifest left describing the run before would have the
    // *next* run prune against a tree that no longer exists, leaving behind files
    // no source produces — an importable module nobody wrote. a tree the compile
    // gave up on part of the way holds only some of the modules, so which ones python
    // would import from it is asked of a finished one only
    if compiling.is_err() || !matches!(transpiled, Ok(ExitStatus::Success)) {
        staging.withdraw_launcher();
    }
    match &compiling {
        Ok(()) => staging.finish(&db, &root)?,
        Err(_) => staging.write_manifest()?,
    }

    compiling?;
    reported?;
    // the transpile's verdict is answered after the tree is finished, the way
    // `build` answers it: a diagnostic must not cost the tree, because a `build/`
    // a debugger cannot read is worse than one built from a partial check
    let transpiled = transpiled?;
    if !matches!(transpiled, ExitStatus::Success) {
        return Ok(transpiled);
    }

    eprintln!("\ncompiled {compiled} module(s)");
    if declined_total > 0 {
        let hint = if verbose {
            ""
        } else {
            " (--verbose to list them)"
        };
        eprintln!("{declined_total} function(s) left to the interpreted definition{hint}");
    }
    Ok(ExitStatus::Success)
}

// ── transpile ────────────────────────────────────────────────────────────────

#[allow(clippy::print_stdout)]
pub(crate) fn cmd_transpile(
    file: Option<&PathBuf>,
    reverse: bool,
    existing: ExistingFiles,
    min_version: Option<&str>,
    lowering: &LoweringArgs,
    source_roots: &[SystemPathBuf],
) -> anyhow::Result<ExitStatus> {
    let cwd = std::env::current_dir().context("failed to get current directory")?;
    // the project of what is transpiled, discovered once: the directory a directory argument
    // names, the one holding a file, and for standard input the working directory. a source
    // outside any project, or in one that cannot be read, takes the transpiler's defaults
    let file_directory = file
        .filter(|p| !p.is_dir())
        .and_then(|p| dunce::canonicalize(p).ok())
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let start = match file {
        Some(p) if p.is_dir() => p.as_path(),
        _ => file_directory.as_deref().unwrap_or(&cwd),
    };
    let project = ResolvedProject::discover(start, source_roots);
    let mut config = version_config(min_version, project.as_ref().ok())?;
    lowering.apply(&mut config, project.as_ref().ok())?;
    let target = config.min_version.to_string();
    by_stage::stamps::fill_discovered(&mut config.stamps, &cwd, Some(&target));

    // a directory argument transpiles the whole tree in place: forward turns
    // every `.by` into a `.py` (type-aware, one shared project db); reverse
    // turns every `.py` into a `.by`. this is the project-level counterpart to
    // the single-file/stdin path below
    if let Some(p) = file {
        if p.is_dir() {
            return cmd_transpile_dir(p, reverse, existing, &config, project);
        }
    }
    if existing == ExistingFiles::Overwrite {
        anyhow::bail!("`--overwrite` is for a directory, and one file is written to stdout");
    }

    let (source, path) = match file {
        Some(p) => {
            // a python source may declare its own encoding, which is decoded on
            // the way in — everything downstream speaks utf-8
            let bytes = fs::read(p).with_context(|| format!("{}", p.display()))?;
            let decoded = crate::by_source_encoding::decode(&bytes)
                .map_err(|e| anyhow::anyhow!("{e}"))
                .with_context(|| format!("{}", p.display()))?;
            (decoded.text, Some(p.as_path()))
        }
        None => {
            let mut s = String::new();
            io::stdin()
                .read_to_string(&mut s)
                .context("failed to read stdin")?;
            (s, None)
        }
    };
    // a typed transpile reads this from the file's settings. standard input is no file, so
    // it is the project's
    let config = Config {
        compatibility: path.is_none() && project.as_ref().is_ok_and(ResolvedProject::compatibility),
        ..config
    };

    let is_python = path
        .map(|p| {
            p.extension()
                .and_then(std::ffi::OsStr::to_str)
                .is_some_and(|e| matches!(e, "py" | "pyi"))
        })
        .unwrap_or(false);
    let is_stub = path
        .map(|p| {
            p.extension()
                .and_then(std::ffi::OsStr::to_str)
                .is_some_and(|e| matches!(e, "pyi" | "byi"))
        })
        .unwrap_or(false);
    let config = Config {
        is_python,
        is_stub,
        ..config
    };

    let output = if reverse {
        by_transforms::reverse_transpile(&source, &config).map_err(|e| anyhow::anyhow!("{e}"))?
    } else if let Some(p) = path.filter(|_| !config.is_python) {
        // run ty's full check on the file so that diagnostics (parse
        // errors, type errors, etc.) render in the same form as
        // `by check`. parse errors abort transpile; other diagnostics
        // are displayed but non-fatal — many basedpython type forms
        // (literal-type promotion, `&` intersection, etc.) look like
        // type errors to ty but are valid in `.by` source
        let abs = dunce::canonicalize(p).with_context(|| format!("{}", p.display()))?;
        let sys_path = SystemPath::from_std_path(&abs)
            .with_context(|| format!("non-utf8 path: {}", abs.display()))?;
        let project_root = sys_path.parent().unwrap_or(sys_path);
        let system = OsSystem::new(project_root);
        let mut project_metadata = project?.metadata().clone();
        // the check runs at the version the output is for, so it reads the syntax that
        // python reads
        project_metadata.apply_override_options(analysed_at(config.min_version)?);
        let rebuilder = Rebuilder::for_sources(
            project_metadata.clone(),
            project_root.to_path_buf(),
            vec![sys_path.to_path_buf()],
        );
        let mut db = by_stage::project::project_database(project_metadata, system)?;
        let file = system_path_to_file(&db, sys_path)
            .with_context(|| format!("file not found in db: {sys_path}"))?;

        // mirror `by check <path>`: explicitly include the target so
        // it's always checked regardless of the project's include
        // configuration
        db.project()
            .set_included_paths(&mut db, vec![sys_path.to_path_buf()]);

        let mut diagnostics = reported_by_check(&db, file);
        let has_parse_error = diagnostics.iter().any(|d| {
            matches!(d.id(), DiagnosticId::InvalidSyntax) && d.severity() >= Severity::Error
        });

        if has_parse_error {
            render_diagnostics(&db, &diagnostics)?;
            return Ok(ExitStatus::Failure);
        }

        let rebuild = || Some(rebuilder.rebuild());
        match by_transforms::transpile_typed(&db, file, &config, Some(&rebuild)) {
            Ok(out) => {
                if !diagnostics.is_empty() {
                    render_diagnostics(&db, &diagnostics)?;
                }
                out
            }
            Err(e) => {
                diagnostics.push(transpile_failure_diagnostic(file, &e));
                render_diagnostics(&db, &diagnostics)?;
                return Ok(ExitStatus::Failure);
            }
        }
    } else {
        by_transforms::transpile_analysed_at(&source, &config, config.min_version)
            .map_err(|e| anyhow::anyhow!("{e}"))?
    };

    print!("{output}");
    Ok(ExitStatus::Success)
}

// ── directory transpile ───────────────────────────────────────────────────────

/// What a directory transpile does with a file that is already where it writes one, and holds
/// something else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExistingFiles {
    Keep,
    Overwrite,
}

/// What [`write_in_place`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
enum InPlaceWrite {
    Written,
    /// the file already held the text
    Unchanged,
    /// nothing was written, and whatever was at the path is as it was, for the reason given
    Kept(String),
}

/// Writes `text` to `path` in the source tree, where a file already there can be one the author
/// wrote.
///
/// A link at `path` is a file of its own: it is replaced, and what it leads to is never written,
/// which can be the source `text` was made from.
fn write_in_place(path: &Path, text: &str, existing: ExistingFiles) -> InPlaceWrite {
    try_write_in_place(path, text, existing)
        .unwrap_or_else(|error| InPlaceWrite::Kept(format!("`{}`: {error}", path.display())))
}

fn try_write_in_place(
    path: &Path,
    text: &str,
    existing: ExistingFiles,
) -> io::Result<InPlaceWrite> {
    // made only if nothing is there, so no file is lost between asking and writing
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut file) => {
            if let Err(error) = file.write_all(text.as_bytes()) {
                drop(file);
                fs::remove_file(path).ok();
                return Err(error);
            }
            return Ok(InPlaceWrite::Written);
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }

    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        return Err(io::ErrorKind::IsADirectory.into());
    }
    if metadata.is_file() && fs::read(path)? == text.as_bytes() {
        return Ok(InPlaceWrite::Unchanged);
    }
    match existing {
        ExistingFiles::Keep => Ok(InPlaceWrite::Kept(format!(
            "`{}` already exists and is different, pass `--overwrite` to replace it",
            path.display()
        ))),
        ExistingFiles::Overwrite if metadata.is_file() && metadata.permissions().readonly() => {
            Err(io::ErrorKind::PermissionDenied.into())
        }
        ExistingFiles::Overwrite => {
            replace_file(path, text, &metadata)?;
            Ok(InPlaceWrite::Written)
        }
    }
}

/// Puts a file holding `text` where the file or link `existing` describes is at `path`, in one
/// step, so that a failure leaves the old one whole.
fn replace_file(path: &Path, text: &str, existing: &fs::Metadata) -> io::Result<()> {
    let mut builder = tempfile::Builder::new();
    // a temporary file is its owner's alone unless told otherwise, and this one stays
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = builder.tempfile_in(directory)?;
    file.write_all(text.as_bytes())?;
    if existing.is_file() {
        file.as_file().set_permissions(existing.permissions())?;
    }
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn cmd_transpile_dir(
    dir: &Path,
    reverse: bool,
    existing: ExistingFiles,
    config: &Config,
    project: anyhow::Result<ResolvedProject>,
) -> anyhow::Result<ExitStatus> {
    if reverse {
        reverse_dir(dir, existing, config)
    } else {
        forward_dir(dir, project?.discovered, existing, config)
    }
}

/// Reverse every `.py`/`.pyi` under `dir` into a `.by`/`.byi` in place,
/// deleting the original. Reverse transforms are single-file, so no project db
/// is needed.
///
/// A source the transpiler cannot read, cannot convert, or that panics the
/// checker underneath it is reported and skipped rather than taking the project
/// down with it — the same way ruff reports an unreadable file as an `IOError`
/// diagnostic and lints the rest, and the same way `by check` turns a panic
/// while checking one file into a diagnostic against that file. Converting a
/// tree is not all-or-nothing: one file the transpiler chokes on must not cost
/// the caller every other file's conversion. Each file's original is removed
/// only once its replacement is on disk, so nothing is ever left both deleted
/// and unconverted. One whose replacement would be written over a different file
/// is skipped too, as `existing` says.
fn reverse_dir(dir: &Path, existing: ExistingFiles, config: &Config) -> anyhow::Result<ExitStatus> {
    reverse_dir_converting(dir, existing, config, by_transforms::reverse_transpile)
}

/// [`reverse_dir`], with the conversion of a single source given by the caller so
/// a test can supply one that fails or panics on demand.
#[allow(clippy::print_stderr)]
fn reverse_dir_converting(
    dir: &Path,
    existing: ExistingFiles,
    config: &Config,
    convert: impl Fn(&str, &Config) -> Result<String, String> + std::panic::RefUnwindSafe,
) -> anyhow::Result<ExitStatus> {
    let files = py_source_files(dir);
    if files.is_empty() {
        eprintln!("no .py files found");
        return Ok(ExitStatus::Success);
    }

    // declared before anything is converted: a directory that is a namespace package already
    // stays one, so the declaration changes nothing until the conversion would have
    let namespace_packages = NamespacePackages::of(dir, &files)?;
    if let Some(configuration) = namespace_packages.declare()? {
        eprintln!(
            "declared {} in `environment.namespace-packages` in {}, to keep them namespace \
             packages: in basedpython, a directory below a package root holding a module is a \
             regular package",
            namespace_packages
                .paths()
                .map(|path| format!("`{path}`"))
                .collect::<Vec<_>>()
                .join(", "),
            configuration.display()
        );
    }

    let mut count = 0usize;
    let mut written: Vec<PathBuf> = Vec::new();
    let mut skipped: Vec<(&Path, String)> = Vec::new();
    let mut recoded: Vec<(&Path, String)> = Vec::new();
    for py in &files {
        // a source that is not valid utf-8 is still valid python — PEP 263 lets
        // a file declare its own encoding — so it is decoded here rather than
        // skipped. everything downstream speaks utf-8, so the declaration the
        // file carried stops being true of it and is rewritten to say so
        let bytes = match fs::read(py) {
            Ok(bytes) => bytes,
            Err(e) => {
                skipped.push((py.as_path(), e.to_string()));
                continue;
            }
        };
        let decoded = match crate::by_source_encoding::decode(&bytes) {
            Ok(decoded) => decoded,
            Err(e) => {
                skipped.push((py.as_path(), e));
                continue;
            }
        };
        let is_stub = py.extension().and_then(OsStr::to_str) == Some("pyi");
        let file_config = Config {
            is_python: true,
            is_stub,
            ..config.clone()
        };
        let converted = ruff_db::panic::catch_unwind(|| convert(&decoded.text, &file_config));
        let output = match converted {
            Ok(Ok(output)) => output,
            Ok(Err(e)) => {
                skipped.push((py.as_path(), e));
                continue;
            }
            Err(panic) => {
                skipped.push((py.as_path(), panic.to_string()));
                continue;
            }
        };
        let by = py.with_extension(if is_stub { "byi" } else { "by" });
        match write_in_place(&by, &output, existing) {
            InPlaceWrite::Written => written.push(by),
            InPlaceWrite::Unchanged => {}
            InPlaceWrite::Kept(reason) => {
                skipped.push((py.as_path(), reason));
                continue;
            }
        }
        fs::remove_file(py).with_context(|| format!("{}", py.display()))?;
        if let Some(from) = decoded.recoded_from {
            recoded.push((py.as_path(), from));
        }
        count += 1;
    }

    for (py, from) in &recoded {
        eprintln!("re-encoded {} from {from} to utf-8", py.display());
    }
    for (py, message) in &skipped {
        eprintln!("skipped {}: {message}", py.display());
    }
    eprintln!("reversed {count} file(s) to basedpython");

    // a directory holding a basedpython module is a package without an `__init__.by`
    for initializer in redundant_initializers(dir, &written)? {
        fs::remove_file(&initializer).with_context(|| format!("{}", initializer.display()))?;
        eprintln!(
            "left out {}, which was empty and is not needed in basedpython",
            initializer.display()
        );
    }

    if skipped.is_empty() {
        return Ok(ExitStatus::Success);
    }
    eprintln!("skipped {} file(s)", skipped.len());
    Ok(ExitStatus::Failure)
}

/// Forward-transpile every `.by` under `dir` into a `.py` next to it, and every `.byi` into a
/// `.pyi`, using one shared project db so cross-module types resolve (the same path as `by
/// build`, but written in place rather than to `build/`).
///
/// The whole project is transpiled, since what a module lowers to can depend on the others, and
/// only what is under `dir` is written.
#[allow(clippy::print_stderr)]
fn forward_dir(
    dir: &Path,
    project: DiscoveredProject,
    existing: ExistingFiles,
    config: &Config,
) -> anyhow::Result<ExitStatus> {
    let (db, handles, rebuilder, root) = build_project_db_for(
        &project.transpiled_in_place(),
        BY_SOURCES,
        None,
        None,
        Some(config.min_version),
        None,
    )?;
    let dir = dunce::canonicalize(dir).with_context(|| format!("{}", dir.display()))?;
    // the output goes beside its source, so where that is decides, and not where a link leads
    let is_in_dir = |source: &Path| {
        source.starts_with(&dir)
            || source
                .parent()
                .and_then(|parent| dunce::canonicalize(parent).ok())
                .is_some_and(|parent| parent.starts_with(&dir))
    };
    if !handles.iter().any(|(source, _)| is_in_dir(source)) {
        eprintln!("no .by files found");
        return Ok(ExitStatus::Success);
    }

    let roots = module_roots(&db, &root);
    let mut transpiled: Vec<PathBuf> = Vec::new();
    let mut skipped: Vec<(PathBuf, String)> = Vec::new();
    let status = render_check_and_transpile(
        &db,
        &handles,
        OutputFormat::Full,
        &mut Emit {
            config,
            gate: CheckGate::ParseErrorsOnly,
            answers_for: None,
            rebuilder: &rebuilder,
            requirements: &mut by_transforms::RuntimeRequirements::default(),
            // the output lands in the source tree itself, where a runtime file
            // with no `.by` beside it would read as a module the author wrote —
            // to `by check`, to the linter, to `by transpile --reverse`
            runtime: None,
            roots: &roots,
            root: &root,
        },
        |emitted| {
            if !is_in_dir(emitted.by_path) {
                return Ok(());
            }
            let source = emitted.by_path.to_path_buf();
            let destination = source.with_extension(transpiled_extension(&source));
            match write_in_place(&destination, emitted.python, existing) {
                InPlaceWrite::Written | InPlaceWrite::Unchanged => transpiled.push(source),
                InPlaceWrite::Kept(reason) => skipped.push((source, reason)),
            }
            Ok(())
        },
    )?;
    // a directory holding a basedpython module is a package, and the python beside it is read
    // as one only with an `__init__.py`. it is empty, so it says nothing to `by check`, and
    // `by transpile --reverse` converts it back to nothing. only the directories of the python
    // that was written get one
    for package in directory_packages(&db, &roots, transpiled.iter().map(PathBuf::as_path)) {
        // an initializer that is there already makes the directory a package, whatever it holds
        let initializer = package.join("__init__.py");
        if !initializer.is_file()
            && let InPlaceWrite::Kept(reason) = write_in_place(&initializer, "", existing)
        {
            skipped.push((initializer, reason));
        }
    }

    if skipped.is_empty() {
        return Ok(status);
    }
    for (source, message) in &skipped {
        eprintln!("skipped {}: {message}", source.display());
    }
    eprintln!("skipped {} file(s)", skipped.len());
    Ok(ExitStatus::Failure)
}

/// Every first-party `.py`/`.pyi` file under `root`, skipping non-source
/// directories and symlinks.
fn py_source_files(root: &Path) -> Vec<PathBuf> {
    WalkDir::new(root)
        .into_iter()
        .filter_entry(may_contain_sources)
        .filter_map(Result::ok)
        .filter(|e| {
            let p = e.path();
            !e.path_is_symlink()
                && p.extension()
                    .and_then(OsStr::to_str)
                    .is_some_and(|x| matches!(x, "py" | "pyi"))
        })
        .map(walkdir::DirEntry::into_path)
        .collect()
}

// ── traceback rewriting ────────────────────────────────────────────────────────

/// filename of the python entry-point shim `by run` writes into the build dir
pub(crate) const BY_RUNNER_FILENAME: &str = "_by_runner.py";

/// the python half of a `by repl` session, which `by repl` runs out of the run's directory
pub(crate) const BY_REPL_FILENAME: &str = "_by_repl.py";

const BY_REPL_SRC: &str = r#"# generated by `by repl` — the python half of a session, see `by_repl.rs`
# the names the interpreter puts in a script's namespace before the script runs, read from this
# file's, which is one, before anything here binds a name. the session's `__main__` is given them
_SCRIPT_NAMES = frozenset(globals())

import ast
import codecs
import importlib.machinery
import io
import json
import linecache
import os
import select
import signal
import socket
import stat
import sys
import threading
import types

if sys.platform != "win32":
    import termios

import _by_runner

# what a terminal sends around a paste, and an editor around an input it sends whole
_PASTE_START = "\x1b[200~"
_PASTE_END = "\x1b[201~"

_INTERACTIVE = sys.stdin.isatty()
# whether python's `input` reads the terminal by itself, rather than what `sys.stdin` is
_TYPED = _INTERACTIVE and sys.stdout.isatty()
# whether an editor listens for events: what standard input is read for, and what becomes of an
# input
_EVENTS = os.environ.pop("BY_REPL_EVENTS", None) == "1"


# a program can take either away, or put its own in its place. windows has no `poll`
_SELECT, _POLL = select.select, getattr(select, "poll", None)
_READ = getattr(select, "POLLIN", None)


def _ready(files, timeout=0):
    """The descriptors of `files` a read of which does not wait, once there is one, or at once with
    a `timeout` of 0."""
    try:
        return [file.fileno() for file in _SELECT(files, [], [], timeout)[0]]
    except ValueError:
        # one is over 1023. `poll` takes any, but on macos no device, and it misses the end of a fifo
        if _POLL is None:
            raise
    poll = _POLL()
    for file in files:
        poll.register(file, _READ)
    return [descriptor for descriptor, _ in poll.poll(timeout)]


def _read_waits(descriptor):
    """Whether a read of `descriptor` waits until something arrives, as far as it says."""
    if not os.get_blocking(descriptor):
        return False
    try:
        attributes = termios.tcgetattr(descriptor)
    except termios.error:
        # it is no terminal
        return True
    # a program can have a terminal give up on a read by itself
    return bool(attributes[3] & termios.ICANON) or attributes[6][termios.VMIN] != 0


def _holds_input(pipe):
    """Whether there is anything to read in `pipe`, on windows."""
    import _winapi
    import msvcrt

    try:
        return _winapi.PeekNamedPipe(msvcrt.get_osfhandle(pipe.fileno()), 0)[0] > 0
    except OSError:
        # its other end has closed, or it is a console
        return False


# the most bytes that one read of standard input asks for, which is what a pipe holds
_MOST_READ = 65536


class _CtrlC:
    """Which ctrl-c is raised, and where. The session holds each one that arrives while it does
    work of its own, and lets it through, to the handler the program has for it, only while the
    program's code runs or an input is waited for: so an input is never read by half, a message never cut short, and
    the end of an input never left untold. Only the main thread receives signals, so only it holds
    any."""

    def __init__(self):
        # the program's handler, while the session has its own in the place of it
        self._handler = None
        self._arrived = False
        self._holding = self._hold_one
        # whether a read that is under way has read nothing yet, `None` with none under way
        self._is_waiting = None

    def _hold_one(self, *_):
        self._arrived = True
        is_waiting, self._is_waiting = self._is_waiting, None
        if is_waiting is not None and is_waiting():
            self.check()
            # the program's handler has not raised, so the read goes on
            self._is_waiting = is_waiting

    def is_held(self):
        return (
            threading.current_thread() is threading.main_thread()
            and signal.getsignal(signal.SIGINT) is self._holding
        )

    def hold(self):
        """Hold each ctrl-c from now on, unless the program has them ignored, or handled by what
        python knows nothing of and so could not put back."""
        handler = signal.getsignal(signal.SIGINT)
        if handler in (None, signal.SIG_IGN, self._holding):
            return
        # one that arrived before is the one that has just been raised
        self._handler, self._arrived = handler, False
        signal.signal(signal.SIGINT, self._holding)

    def release(self):
        """Give the program its handler back, and one that was held to it."""
        if signal.getsignal(signal.SIGINT) is not self._holding:
            return
        signal.signal(signal.SIGINT, self._handler)
        arrived, self._arrived = self._arrived, False
        if arrived:
            signal.raise_signal(signal.SIGINT)

    def let_through(self, call, *args):
        """Call `call`, which a ctrl-c interrupts. Each is held again once it has ended, if each
        was."""
        if not self.is_held():
            return call(*args)
        try:
            try:
                self.release()
                return call(*args)
            finally:
                self.hold()
        except BaseException:
            # one that arrived as the others were about to be held kept them from it
            self.hold()
            raise

    def read(self, read_into, size):
        """What `read_into` reads into a buffer of `size` bytes. A ctrl-c interrupts it for as long
        as it has read nothing, and is held from then on, where python would drop what was read."""
        # the buffer is filled for each read, and a program can ask for all of a large input at once
        size = min(size, _MOST_READ)
        # what no text in utf-8 holds, and in any other encoding no line is, which ends in a newline
        unread = b"\xff" * size
        data = bytearray(unread)
        self._is_waiting = lambda: data == unread
        try:
            self.check()
            count = read_into(data)
        finally:
            self._is_waiting = None
        return None if count is None else bytes(data[:count])

    def check(self):
        """Raise the one that is held, if one is."""
        if self._arrived:
            self.let_through(lambda: None)


_CTRL_C = _CtrlC()


class _HoldingCtrlC:
    """Hold a ctrl-c that arrives inside the block, which the program's code can be what enters,
    until the block has finished."""

    def __enter__(self):
        self._holds = (
            threading.current_thread() is threading.main_thread() and not _CTRL_C.is_held()
        )
        if self._holds:
            _CTRL_C.hold()

    def __exit__(self, *_):
        if self._holds:
            _CTRL_C.release()


class _Stdin(io.RawIOBase):
    """Standard input, `stdin` as python opened it, that is waited for. While the session waits for
    a line a ctrl-c is raised only where none has begun to arrive: python drops what it has read of
    one when it is interrupted, and the rest would be read as a line of its own.

    The session is given one line at a time, so that python's buffers hold none that is for the
    program, and the program is given every whole one there is, so that they hold no start of one
    when the session reads next."""

    name = "<stdin>"
    mode = "rb"

    def __init__(self, stdin):
        super().__init__()
        # which would close what it reads as it goes
        self._stdin = stdin
        # what has been read and not given yet
        self._ahead = b""
        # whether a part of the line the session is reading has been read
        self._in_line = False
        # how the line that has arrived in part starts, whose rest is then on its way
        self._cut = b""
        # whether the session is what reads, and what it waits for, if that is said
        self._is_for_session = False
        self._session_waits_for = None
        # what was said to be waited for, until something arrives for it
        self._said = None
        # whether an input was said to be while a line could be on its way for a wait that an
        # interrupt had ended. a terminal drops one when ctrl-c is typed there, and not when an
        # editor asks for the interrupt, and the two look the same from here
        self._is_line_owed = False
        # whether that line has come and the input has not, which is then a paste still to come
        # whatever is asked for before: the line can be one that reads this itself
        self._is_input_owed = False
        # tells an editor what is waited for
        self.say = lambda purpose, again: None
        # closes when the editor has gone, and is never written to. `None` with no editor
        self.editor = None

    def for_session(self, purpose, read):
        """What `read` returns, whose reads of this are the session's, for `purpose`."""
        # what the program has left of a line is its own to have left
        self._in_line = False
        self._is_for_session, self._session_waits_for = True, purpose
        try:
            return read()
        finally:
            self._is_for_session = False

    def is_read_by_session(self):
        # a thread of the program's can read while the session waits to
        return self._is_for_session and threading.current_thread() is threading.main_thread()

    def _waits(self, purpose):
        """Say that `purpose` is about to be waited for, unless it is not: an editor sends one thing
        each time, so a wait that one can be on its way to already is not said again, or is said to
        be the one there was where something else has been waited for since."""
        again = (
            self._is_input_owed
            and purpose in ("input", "continuation")
            and self._said != "input"
        )
        if again:
            purpose = "input"
            # what the program left of a line is no input that was asked for
            self._is_line_owed = bool(self._cut)
        if purpose in (None, self._said) or self._cut or self._has_arrived():
            return
        if self._said == "input" and purpose == "continuation":
            # the line that was owed is the start of an input. the framed input that was asked for
            # is still to come, and is no more of it
            return
        self.say(purpose, again)
        self._is_line_owed = purpose == "input" and self._said is not None
        self._said = purpose

    def _arrives(self, arrived):
        """Something has, and with it what was said to be waited for, unless it is only the line that
        was owed, which no paste is."""
        line = self._cut + arrived
        if _PASTE_START.encode("ascii") in line:
            self._is_line_owed = self._is_input_owed = False
            self._said = None
        elif self._is_line_owed:
            self._is_input_owed = True
        else:
            # the rest of a line is for what its start came for
            if self._said != "program" and not self._cut:
                self._is_input_owed = False
            self._said = None
        # the most of a line that says whether it is a paste
        self._cut = line[line.rfind(b"\n") + 1 :][: len(_PASTE_START)]
        self._is_line_owed = self._is_line_owed and bool(self._cut)

    def typed(self, purpose, prompt):
        """The next line typed for the session at the terminal this is, which python reads by
        itself, so an editor that goes while one is waited for is not noticed until the next."""
        if self._editor_has_gone() and not self._has_arrived():
            raise EOFError
        with _HoldingCtrlC():
            # python starts a line of its own, so no rest of one is on its way
            self._cut = b""
            self._waits(purpose)
        line = self.for_session(None, lambda: _CTRL_C.let_through(input, prompt))
        self._said, self._cut = None, b""
        self._is_line_owed = self._is_input_owed = False
        return line

    def readable(self):
        return True

    def fileno(self):
        return self._stdin.fileno()

    def isatty(self):
        return self._stdin.isatty()

    def _has_arrived(self):
        """Whether a read is known not to wait. Windows says so of no pipe."""
        return sys.platform != "win32" and bool(_ready([self]))

    def _editor_has_gone(self):
        return self.editor is not None and bool(_ready([self.editor]))

    def _has_ended(self):
        """Whether nothing more arrives because the editor has gone, once that is known: something
        that has arrived is read first. Windows waits for no pipe and a socket at once, so there it
        is known only of an editor that has gone before this is waited for."""
        if self.editor is None:
            return False
        if sys.platform == "win32":
            return self._editor_has_gone() and not _holds_input(self)
        timeout = None if _read_waits(self.fileno()) else 0
        if _ready([self, self.editor], timeout) != [self.editor.fileno()]:
            return False
        # they are looked at one after the other, and the editor can have sent something between
        return not _ready([self])

    def readinto(self, buffer):
        if not len(buffer):
            return 0
        is_for_session = self.is_read_by_session()
        if not self._ahead:
            # nothing that has been read is lost to a ctrl-c, nor that it has been
            with _HoldingCtrlC():
                self._waits(self._session_waits_for if is_for_session else "program")
                stdin = self._stdin.buffer.raw
                if not _CTRL_C.is_held() or (is_for_session and self._in_line):
                    arrived = b"" if self._has_ended() else stdin.read(len(buffer))
                else:
                    arrived = _CTRL_C.read(
                        lambda data: 0 if self._has_ended() else stdin.readinto(data), len(buffer)
                    )
                if arrived is None:
                    return None
                self._ahead = arrived
                if arrived:
                    self._arrives(arrived)
                else:
                    # a terminal goes on after an end of input, which is what came for the wait: the
                    # rest of no line does
                    self._said, self._cut, self._is_line_owed = None, b"", False
        newline = self._ahead.find if is_for_session else self._ahead.rfind
        end = min(newline(b"\n") + 1 or len(self._ahead), len(buffer))
        data, self._ahead = self._ahead[:end], self._ahead[end:]
        buffer[: len(data)] = data
        self._in_line = bool(data) and not data.endswith(b"\n")
        return len(data)


class _Shared:
    """What the session goes on reading when the program is done with it: `with sys.stdin` closes
    it, and so does a wrapper the program has made of `sys.stdin.buffer` as it goes."""

    def close(self):
        pass

    def detach(self):
        raise io.UnsupportedOperation("detach")


class _SharedBuffer(_Shared, io.BufferedReader):
    pass


class _SharedText(_Shared, io.TextIOWrapper):
    """What is no text is an error as `errors` says to the program. the session reads each such
    byte as half a surrogate pair, where an error would lose the line it is in, and with it the
    end of an input."""

    def __init__(self, raw, errors, **options):
        self._errors = errors
        self._raw = raw
        codecs.register_error("by-repl", self._decoded)
        super().__init__(_SharedBuffer(raw), errors="by-repl", **options)

    def _decoded(self, error):
        is_for_session = self._raw.is_read_by_session()
        return codecs.lookup_error("surrogateescape" if is_for_session else self._errors)(error)

    def reconfigure(self, *, encoding=None, errors=None, **options):
        if encoding is None and errors is None:
            super().reconfigure(**options)
            return
        # as python has it for an encoding named alone
        errors = "strict" if errors is None else errors
        codecs.lookup_error(errors)
        super().reconfigure(encoding=encoding, errors="by-repl", **options)
        self._errors = errors

    @property
    def errors(self):
        return self._errors


def _stdin():
    """Standard input as the session and the program both read it. A file is never waited for, and
    a terminal is read as python reads one unless an editor listens for when the program does."""
    stdin = sys.stdin
    if _EVENTS:
        # an editor writes utf-8, whatever the machine python runs on takes a user to type
        stdin.reconfigure(encoding="utf-8", errors=stdin.errors)
    # on windows a pipe says that it is seekable too
    is_file = stdin.seekable() and not stat.S_ISFIFO(os.fstat(stdin.fileno()).st_mode)
    if is_file or (_INTERACTIVE and not _EVENTS):
        return stdin
    lines = _SharedText(
        _Stdin(stdin),
        stdin.errors,
        encoding=stdin.encoding,
        # as python opens its own
        newline=None if sys.platform == "win32" else "\n",
    )
    lines.mode = "r"
    return lines


_STDIN = sys.stdin = sys.__stdin__ = _stdin()
# what reads `_STDIN`, where that is not python's own
_RAW_STDIN = _STDIN.buffer.raw if isinstance(_STDIN, _SharedText) else None


class _Session:
    """The connection to `by repl`, which says whether an input is whole and what it runs as."""

    def __init__(self):
        port = int(os.environ.pop("BY_REPL_PORT"))
        token = os.environ.pop("BY_REPL_TOKEN")
        self._socket = socket.create_connection(("127.0.0.1", port))
        self._reader = self._socket.makefile("r", encoding="utf-8", newline="\n")
        # a thread of the program's can read standard input while the main thread talks to
        # `by repl`, and each message goes whole
        self._lock = threading.Lock()
        # the event that the last input has finished, until the editor has been told
        self._finished = None
        # the start of an input, read along with the end of the one before it
        self.next_line = None
        # alone on its line, which is all `by repl` reads of a connection before it is the token
        token = (token + "\n").encode("ascii")
        self._socket.sendall(token)
        # closes when the editor has gone, and is never written to
        self.editor = None
        editor_port = int(os.environ.pop("BY_REPL_EDITOR_PORT"))
        if _EVENTS:
            self.editor = socket.create_connection(("127.0.0.1", editor_port))
            self.editor.sendall(token)

    def _send(self, message):
        data = (json.dumps(message) + "\n").encode("utf-8")
        with self._lock:
            self._socket.sendall(data)

    def tell(self, message):
        with _HoldingCtrlC():
            self._send(message)

    def ask(self, message):
        self.tell(message)
        line = self._reader.readline()
        if not line:
            raise EOFError
        return json.loads(line)

    def event(self, event):
        """Tell the editor `event`, after what has been printed so far: it is in the pipes
        before the event is sent."""
        if not _EVENTS:
            return
        _flush()
        self.tell({"event": event})

    def finishes(self, number, ran):
        """What `finish` says of input `number`: whether it `ran`. The module the session starts
        in, input 0, is no input of the editor's."""
        if number:
            self._finished = {"finished": number, "ran": ran}

    def does_not_run(self, text, framed):
        """Number `text`, an input that `by repl` is not asked about, and which came `framed` or
        not."""
        if not _is_text(text):
            # half a surrogate pair is no text in json either
            text = "".join(
                "\N{REPLACEMENT CHARACTER}" if "\ud800" <= character <= "\udfff" else character
                for character in text
            )
        self.finishes(self.ask({"dropped": text, "framed": framed})["input"], False)

    def finish(self):
        """Tell the editor that the last input has finished, if it has not been told."""
        if self._finished is not None and _EVENTS:
            # a ctrl-c that this lets through leaves the event to be told
            _flush()
            finished, self._finished = self._finished, None
            self.tell({"event": finished})


def _say_interrupted():
    sys.stderr.write("\nKeyboardInterrupt\n")


def _flush():
    # each can be an object of the program's
    for stream in (sys.stdout, sys.stderr):
        _CTRL_C.let_through(stream.flush)


def _read(prompt, purpose):
    """The next line, which an editor is told that `purpose` waits for once it has to be."""
    # what the last input printed is out before anything else is read, as it is on a terminal,
    # wherever the streams go
    _flush()
    if _INTERACTIVE and _RAW_STDIN is None:
        return _CTRL_C.let_through(input, prompt) + "\n"
    if _TYPED:
        return _RAW_STDIN.typed(purpose, prompt) + "\n"
    if _INTERACTIVE:
        sys.stdout.write(prompt)
        _flush()
    if _RAW_STDIN is None:
        line = _STDIN.readline()
    else:
        line = _RAW_STDIN.for_session(purpose, _STDIN.readline)
    if not line:
        raise EOFError
    return line


def _is_text(text):
    """Whether `text` holds none of what python reads bytes that are no text as."""
    try:
        text.encode("utf-8")
    except UnicodeEncodeError:
        return False
    return True


def _read_input(session):
    """The next input, and whether it came framed: a framed block, or lines until `by repl` says
    they are whole."""
    # one that arrived since the last input is not about this one, which can be here already
    _CTRL_C.check()
    line, session.next_line = session.next_line or _read(">>> ", "input"), None
    if line.startswith(_PASTE_START):
        return _read_framed(session, line), True
    text = ""
    while True:
        line, another, rest = line.partition(_PASTE_START)
        text += line
        if another:
            # an input of its own, so there is no more of this one
            session.next_line = another + rest
            return text, False
        if not _is_text(text):
            return text, False
        status = session.ask({"status": text})["status"]
        _CTRL_C.check()
        if status != "incomplete":
            return text, False
        line = _read("... ", "continuation")


def _read_framed(session, line):
    """The framed block that starts with `line`. A ctrl-c drops it whole, and nothing is left to
    run: what has yet to arrive of it is read, as far as its end, or the start of another block
    for one that is never sent the end of. It is an input that did not run all the same, unless it
    is blank, which is known no earlier than what it holds is."""
    text, line = "", line[len(_PASTE_START):]
    dropped = said = False
    while True:
        try:
            if line is None:
                line = _read("", None)
            _CTRL_C.check()
        except KeyboardInterrupt:
            dropped = True
        another = ""
        if dropped:
            line, another, rest = (line or "").partition(_PASTE_START)
        line, ended, after = line.partition(_PASTE_END)
        text += line
        line = None
        if not another:
            _, another, rest = after.partition(_PASTE_START)
        if another:
            session.next_line = another + rest
        ended = ended or another
        if dropped and not said and (text.strip() or ended):
            if text.strip():
                session.does_not_run(text, framed=True)
            _say_interrupted()
            said = True
        if ended:
            return "" if dropped else text


def _codes(reply, text, filename):
    """The code objects of the python `by repl` wrote for `text`, in `reply`, which run for
    it, named `filename` and at the lines of `text`."""
    generated = reply["lines"]
    widths = [len(line.rstrip("\r\n")) for line in text.splitlines()]

    def by_line(line):
        mapped = generated[line - 1] if line is not None and 0 < line <= len(generated) else None
        return 0 if mapped is None else mapped + 1

    def width(line):
        return widths[line - 1] if 0 < line <= len(widths) else 0

    module = ast.parse(reply["python"])
    body = [module.body[index] for index in reply["statements"]]
    if not body:
        return []
    if reply["display"]:
        # compiled as python's repl compiles an input, each expression statement prints its value
        code = compile(ast.Interactive(body=body), filename, "single", dont_inherit=True)
    else:
        code = compile(ast.Module(body=body, type_ignores=[]), filename, "exec", dont_inherit=True)
    return [_by_runner._relined(code, filename, by_line, width)]


def _execute(session, namespace, number, codes):
    """Run `codes`, input `number`'s, which is part of the session from the moment it starts,
    whatever it raises."""
    session.finishes(number, True)
    session.tell({"ran": number})
    try:
        for code in codes:
            _CTRL_C.let_through(exec, code, namespace)
    except SystemExit:
        raise
    except BaseException:
        try:
            _CTRL_C.let_through(_report, *sys.exc_info())
        except KeyboardInterrupt:
            _say_interrupted()


def _report(kind, error, traceback):
    # the program's own code says what its exceptions are, and can be what standard error is
    sys.stderr.write(_by_runner.format_exception(kind, error, traceback))


def _run(session, namespace, text, framed):
    """Run `text`, an input, which came `framed` or not. Whether it ran, which makes it part of the
    session whatever it raised, is what the session tells the editor once it has finished."""
    reply = session.ask({"run": text, "framed": framed})
    number = reply["input"]
    session.finishes(number, False)
    # as python's repl drops an input interrupted while it compiles
    _CTRL_C.check()
    if "python" not in reply:
        # refused: `by repl` has said why
        return
    filename = f"<by-input-{number}>"
    # what a traceback quotes for a line of the input, for as long as the session lasts
    linecache.cache[filename] = (len(text), None, text.splitlines(True), filename)
    try:
        codes = _codes(reply, text, filename)
    except Exception:
        sys.stderr.write("error: the python this input was transpiled to does not compile:\n")
        sys.stderr.write(_by_runner.format_exception(*sys.exc_info()))
        return
    _CTRL_C.check()
    _execute(session, namespace, number, codes)


def _start_in(session, main_module, start):
    """Run the module the session starts in, which `start` is what `by repl` wrote for, as
    `__main__`: in the session's namespace, with the module's file, package and spec, as `by
    run` runs it, so its relative imports resolve and a spawned process finds it. A file
    `--module` gave the path of runs as `by run` runs one, as a script: in no package, with its
    own directory at the head of `sys.path`."""
    by_path = start["file"]
    try:
        if "script" in start:
            # the project's own file, whose directory is at the head of `sys.path` already
            loader = (
                _by_runner._ByModuleLoader("__main__", by_path)
                if _by_runner.is_by_module(by_path)
                else importlib.machinery.SourceFileLoader("__main__", by_path)
            )
            package = spec = None
        else:
            # which imports the packages it is in
            _, spec = _CTRL_C.let_through(_by_runner._entry_spec, start["module"])
            loader, package = spec.loader, spec.parent
        codes = _codes(start, start["text"], by_path)
    except Exception:
        sys.stderr.write(_by_runner.format_exception(*sys.exc_info()))
        return
    if "script" in start:
        if sys.version_info < (3, 15):
            main_module.__cached__ = None
        # as python gives a script them: the path as it was typed, and that path made absolute,
        # which through a symbolic link names the link
        sys.argv = [start["argument"]]
        main_module.__file__ = start["absolute"]
    else:
        sys.argv = [by_path]
        main_module.__file__ = by_path
    main_module.__loader__ = loader
    main_module.__package__ = package
    main_module.__spec__ = spec
    _CTRL_C.check()
    _execute(session, main_module.__dict__, start["input"], codes)


def main():
    _CTRL_C.hold()
    try:
        _session()
    finally:
        # before 3.14, python ends as one that was interrupted does once a ctrl-c was raised inside
        # an `exec` or `eval` of a string, as a `namedtuple` makes, though the session went on.
        # it forgets that as it runs another
        eval("None")
        # what the program leaves to run as python ends is interrupted as it is without a session
        _CTRL_C.release()


def _session():
    session = _Session()
    sys.meta_path.insert(0, _by_runner._ByFinder())
    sys.excepthook = _by_runner._excepthook
    # each of the project's directories at the head of `sys.path`, in order, named as `by run`
    # names them to the runner
    search_path = [path for flag, path in zip(sys.argv[1::2], sys.argv[2::2]) if flag == "--path"]
    _by_runner._install_in_place(search_path)
    sys.argv = [""]
    main_module = _by_runner._script_main(_SCRIPT_NAMES)
    sys.modules["__main__"] = main_module
    namespace = main_module.__dict__
    if _RAW_STDIN is not None:
        _RAW_STDIN.say = lambda purpose, again: session.event(
            {"reading": purpose, "again": True} if again else {"reading": purpose}
        )
        _RAW_STDIN.editor = session.editor
        if hasattr(os, "register_at_fork"):
            # a process the program forks reads by itself, and can have closed what it was given
            os.register_at_fork(after_in_child=lambda: setattr(_RAW_STDIN, "editor", None))
    try:
        start = session.ask({"start": True})
        _CTRL_C.check()
        if "module" in start or "script" in start:
            _start_in(session, main_module, start)
    except KeyboardInterrupt:
        # there is no session yet for it to go on in: the module it starts in has not run
        _say_interrupted()
        raise SystemExit(128 + signal.SIGINT) from None
    except EOFError:
        return
    if _INTERACTIVE:
        try:
            import readline  # noqa: F401 — line editing for `input`
        except ImportError:
            pass
    while True:
        try:
            _inputs(session, namespace)
            return
        except KeyboardInterrupt:
            # a second one, that arrived before the first was dealt with and is dealt with as it is
            pass


def _inputs(session, namespace):
    """Read inputs and run them, until there are no more."""
    while True:
        try:
            _CTRL_C.hold()
            session.finish()
            text, framed = _read_input(session)
            if not text.strip():
                continue
            if not _is_text(text):
                session.does_not_run(text, framed)
                sys.stderr.write(f"error: the input is no text in {_STDIN.encoding}\n")
                continue
            _run(session, namespace, text, framed)
        except EOFError:
            # the end of the session's input, or `by repl` has gone, and with it the session
            if _INTERACTIVE:
                sys.stdout.write("\n")
            return
        except KeyboardInterrupt:
            _CTRL_C.hold()
            _say_interrupted()


if __name__ == "__main__":
    main()
"#;

/// the service messages an IDE's test runner reads, which the reporters of pytest's run and of
/// django's write
const BY_TEAMCITY_FILENAME: &str = "_by_teamcity.py";

const BY_TEAMCITY_SRC: &str = r###"# generated by `by run` — the TeamCity service messages a test run is reported as
import codecs
import collections
import inspect
import os
import pprint
import re

import _by_runner

# the id of what the suites of files are in
ROOT = "0"

# set to `teamcity` by an IDE that reads the run as TeamCity service messages
_REPORTER = "BY_TEST_REPORTER"


def asked_for():
    """Whether the run is to be reported. A `ValueError` for a reporter there is none of."""
    return is_reporter(os.environ.get(_REPORTER))


def taken():
    """What the run was asked to be reported by, which it is asked by alone: a run of tests a test
    starts, in this python or one of its own, is not, and what that writes is the test's output."""
    return os.environ.pop(_REPORTER, None)


def put_back(reporter):
    """Ask what this python does after the run what `taken` was asked."""
    if reporter is not None:
        os.environ[_REPORTER] = reporter


def is_reporter(reporter):
    """Whether `reporter` is one, as `asked_for` answers it."""
    if reporter and reporter != "teamcity":
        raise ValueError(f"{_REPORTER} is {reporter!r}, and the one reporter is teamcity")
    return bool(reporter)


class Ids:
    """The ids of the nodes of a run's tree, each of which is one node's."""

    def __init__(self):
        # the ids written, and how many were asked for of each
        self._written = {ROOT}
        self._asked = collections.Counter()

    def of(self, node):
        """An id no other node has for one that is called `node`, which an earlier one can be: two
        tests can be, and a test that runs again, or a suite opened again, has had its own."""
        node = node or "?"
        unique = node
        while unique in self._written:
            self._asked[node] += 1
            unique = f"{node}#{self._asked[node] + 1}"
        self._written.add(unique)
        return unique


def message(kind, **attributes):
    """The line of a service message, without the attributes that are `None`. Each attribute is
    escaped as `_escape` escapes it, so the line holds no control character but a tab, and no half
    of a surrogate pair, and it is written as `written` writes it."""
    text = "".join(
        f" {key}='{_escape(value)}'" for key, value in attributes.items() if value is not None
    )
    return f"##teamcity[{kind}{text}]\n"


# what is escaped as teamcity's `|0xNNNN` of a utf-16 code unit: every control character below
# 0x20 but three, a tab, which the reader's parser takes as it is, and which no reader ends a line
# at, and a line feed and a carriage return, which teamcity escapes its own way. python's
# `splitlines` ends a line at 0x0b, 0x0c and 0x1c to 0x1e, and a nul ends a c string. and every
# surrogate, which no encoding of unicode has a character for, so that it is sent the one way
# whatever the output's encoding and error handler are
_UNITS = re.compile("[\x00-\x08\x0b\x0c\x0e-\x1f\ud800-\udfff]")


def _escape(value):
    # https://www.jetbrains.com/help/teamcity/service-messages.html#Escaped+Values
    value = (
        value.replace("|", "||")
        .replace("'", "|'")
        .replace("\n", "|n")
        .replace("\r", "|r")
        .replace("[", "|[")
        .replace("]", "|]")
        .replace("\u0085", "|x")
        .replace("\u2028", "|l")
        .replace("\u2029", "|p")
    )
    return _UNITS.sub(_unit, value) if _holds_units(value) else value


# the bytes of the control characters `_UNITS` escapes, which utf-8 writes of them alone
_CONTROL_BYTES = bytes([*range(0x09), 0x0B, 0x0C, *range(0x0E, 0x20)])


def _holds_units(value):
    # whether `value` holds what `_UNITS` escapes, which few values do, told several times faster
    # than a search by `_UNITS` tells it, on the text of a test's output that runs to megabytes
    try:
        encoded = value.encode("utf-8")
    except UnicodeEncodeError:
        # a surrogate
        return True
    return len(encoded.translate(None, _CONTROL_BYTES)) != len(encoded)


def _unit(match):
    return f"|0x{ord(match.group()):04x}"


def written(text, stream):
    """`text`, a line `message` made, as it is written to `stream`: as it is where the stream
    encodes it as utf-8, or writes text rather than bytes, and otherwise in ascii, with every
    other character as teamcity's `|0x` escape of its utf-16, which a reader reads back in any
    encoding that writes ascii as ascii, as latin-1 and cp1252 do, and no other, as utf-16."""
    encoding = getattr(stream, "encoding", None)
    if not isinstance(encoding, str):
        return text
    try:
        utf8 = codecs.lookup(encoding).name == "utf-8"
    except LookupError:
        utf8 = False
    return text if utf8 else text.encode("ascii", "by_teamcity").decode("ascii")


def shown(left, right, pformat=pprint.pformat):
    """How the two sides of a comparison are written, two strings as their text and anything else
    as `pformat` writes it, or `None` for a side that cannot be written."""
    try:
        if not (isinstance(left, str) and isinstance(right, str)):
            left, right = pformat(left), pformat(right)
        # a subclass of `str` writes itself its own way
        return tuple(str.__str__(side) for side in (left, right))
    except (KeyboardInterrupt, SystemExit):
        raise
    except BaseException:
        # a side that cannot be written: pytest says so in its own report
        return None


def _unwritable(error):
    # what an output has no character for, as a service message writes it
    units = error.object[error.start : error.end].encode("utf-16-be", "surrogatepass")
    written = (f"|0x{units[at]:02x}{units[at + 1]:02x}" for at in range(0, len(units), 2))
    return "".join(written), error.end


codecs.register_error("by_teamcity", _unwritable)


def location(path, line=None):
    """The `locationHint` of the 1-based `line` of the file at `path`, or of the file."""
    path, line = _by_runner.project_location(os.fspath(path), line)
    url = "file://" + os.path.abspath(path)
    return url if line is None else f"{url}:{line}"


def function_location(function):
    """The `locationHint` of where `function` is written, or `None` where it can't be told."""
    try:
        function = inspect.unwrap(function)
    except ValueError:
        return None
    code = getattr(function, "__code__", None)
    if code is None:
        return None
    return location(code.co_filename, code.co_firstlineno or None)


def file_name(path):
    """The project file the file at `path` stands for, relative to the project when it is in it."""
    return place(path, None)[0]


# what `place` uses of `os`, bound as this is imported: a test can patch what a module holds while
# it runs
_fspath, _relpath, _abspath = os.fspath, os.path.relpath, os.path.abspath


def place(path, line):
    """The project file the 1-based `line` of the file at `path` stands for, named as `file_name`
    names it, and its line: `None` for a line the transpiler wrote on its own."""
    project_file, line = _by_runner.project_location(_fspath(path), line)
    relative = _relpath(_abspath(project_file), _by_runner.ROOT)
    if relative.split(os.sep)[0] == os.pardir:
        return project_file, line
    return relative.replace(os.sep, "/"), line
"###;

/// the pytest plugin that moves a test module's functions to the `.by` it was
/// transpiled from, so that a failure is reported at the `.by` line that failed
const BY_PYTEST_PLUGIN_FILENAME: &str = "_by_pytest.py";

const BY_PYTEST_PLUGIN_SRC: &str = r###"# generated by `by run` — reports a test at the `.by` line it failed at, for pytest
import ast
import builtins
import codecs
import collections
import contextlib
import contextvars
import copy
import dis
import importlib.machinery
import importlib.util
import inspect
import itertools
import json
import math
import os
import pathlib
import platform
import re
import site
import sys
import sysconfig
import traceback
import types
import warnings

import pytest

# the oldest pytest whose collection of a directory `_ByPackages` takes part in. an older one is
# refused as it loads this, before it reads any hook of it, which it would read by its own older
# hook specifications
_OLDEST_PYTEST = (8, 0)

if getattr(pytest, "version_tuple", (0,)) < _OLDEST_PYTEST:
    raise pytest.UsageError(
        f"`by run` runs pytest {'.'.join(map(str, _OLDEST_PYTEST))} or later, "
        f"and this is pytest {pytest.__version__}"
    )

from _pytest._code import getrawcode
from _pytest._io.pprint import PrettyPrinter
from _pytest._io.saferepr import saferepr
from _pytest.assertion.rewrite import AssertionRewritingHook, assertstate_key, rewrite_asserts
from _pytest.compat import get_real_func
from _pytest.doctest import DoctestModule
from _pytest.logging import _LiveLoggingStreamHandler
from _pytest.pathlib import absolutepath
from _pytest.python import path_matches_patterns
from _pytest.skipping import xfailed_key
from _pytest.warnings import warning_record_to_str

import _pytest._code
import _pytest._code.code
import _pytest.assertion.rewrite
import _pytest.assertion.truncate
import _pytest.assertion.util
import _pytest.config
import _pytest.nodes
import _pytest.python
import _pytest.unittest

import _by_runner
import _by_teamcity
from _by_teamcity import ROOT as _ROOT

# a function of this plugin that an error of the project's code can be raised through sets
# `__tracebackhide__`, by which pytest leaves its frame out of its report of the error, as it
# leaves out the frame of a test helper that sets it. pytest also leaves out its own frames, the
# ones its reports are cut at or filtered of, and takes by's for its own there too (see
# `_take_by_s_frames_for_pytest_s`), so that a report shows the frames pytest alone shows


def _is_by_s(entry):
    # whether the traceback entry `entry` is a frame of by's own python, which runs the program
    return os.path.realpath(entry.frame.code.raw.co_filename) in _by_runner._MACHINERY


def _take_by_s_frames_for_pytest_s():
    """Has pytest take by's frames for its own where it leaves its own out of a report.

    pytest filters a report of a module that fails to import, a test's when it has no frame of the
    test, and a `conftest`'s that fails to load of the frames `filter_traceback` says are its own,
    which by's are too. It starts a collector's report at the first frame that is not of a file
    in pytest's own directory, unless the report has a frame of the collector's file: by's are
    taken for such frames, which a report starts after, as it does after pytest's."""
    own = _pytest._code.filter_traceback

    def filter_traceback(entry):
        return own(entry) and not _is_by_s(entry)

    for module in (_pytest.python, _pytest.config):
        if getattr(module, "filter_traceback", None) is own:
            module.filter_traceback = filter_traceback

    collector_filter = pytest.Collector._traceback_filter

    def traceback_filter(self, excinfo):
        # pytest cuts the traceback of a collector with a path at its first frame outside
        # pytest's directory, where it has none of the collector's file, which is the frame it
        # starts at after the cut whatever comes before it
        if not hasattr(self, "path"):
            return collector_filter(self, excinfo)
        entries = excinfo.traceback
        first = next(
            (index for index, entry in enumerate(entries) if not _in_pytest_or_by_s(entry)),
            None,
        )
        if first:
            excinfo = copy.copy(excinfo)
            excinfo.traceback = entries[first:]
        return collector_filter(self, excinfo)

    pytest.Collector._traceback_filter = traceback_filter


def _in_pytest_or_by_s(entry):
    # whether `entry` is a frame pytest cuts a collector's report after, of a file in its own
    # directory, as `Traceback.cut` tells them, or is by's own
    path = entry.frame.code.path
    in_pytest = isinstance(path, pathlib.Path) and _pytest_s_own(str(path))
    return in_pytest or _is_by_s(entry)


_take_by_s_frames_for_pytest_s()


def _rewritten(hook, source, filename):
    # a test module, or a `conftest`, as pytest's assertion rewriter compiles it, each
    # `assert` rewritten to explain how it failed
    return _rewritten_by(hook.config, source, filename)


# what a module is compiled with, bound as the plugin is loaded: `_Sources` compiles a test module
# again while the test's patches are in place
_parse, _compile_source = ast.parse, compile


def _rewritten_by(config, source, filename):
    # `_rewritten`, by the rewriter of the run of `config`, as pytest's `_rewrite_test` compiles a
    # module it rewrites
    tree = _parse(source, filename=filename)
    rewrite_asserts(tree, source, filename, config)
    return _compile_source(tree, filename, "exec", dont_inherit=True)


def _stands_for(by_path):
    # the `.py` a build writes for a `.by`, at its path, which is the file pytest's own rules
    # are asked about: a run in place has no file of python's for them to see
    return os.path.splitext(os.fspath(by_path))[0] + ".py"


def _rewrites(hook, name, by_path):
    # whether pytest rewrites the assertions of the `.by` module `name` of a program run in
    # place: by its own rule, a test module, a `conftest` or a module it was told to rewrite,
    # asked about the `.py` a build writes for it. a `.by` named on the command line is one
    # pytest was given, which it rewrites whatever its name
    if hook._should_rewrite(name, _stands_for(by_path), hook.config.stash[assertstate_key]):
        return True
    return hook.session is not None and hook.session.isinitpath(absolutepath(by_path))


# pytest compiles a test module itself to rewrite its assertions, and installs the
# rewriter before it imports this plugin, so before any test module or `conftest`. the
# runner compiles each such module as the rewriter does and moves all of it to its
# `.by`, its top level included, as it does every other module of the project
_by_runner.compile_like(AssertionRewritingHook, _rewritten, _rewrites)


def pytest_collect_file(file_path, parent):
    # a `.by` test module is collected where it is, as pytest collects the `.py` a build writes
    # for it: named on the command line, or matching the project's `python_files`. its node id
    # is the `.by`'s, `tests/test_calc.by::test_add`
    __tracebackhide__ = True
    if not _by_runner.is_program_module(file_path):
        return None
    if not parent.session.isinitpath(file_path) and not path_matches_patterns(
        pathlib.Path(_stands_for(file_path)), parent.config.getini("python_files")
    ):
        return None
    ihook = parent.session.gethookproxy(file_path)
    return ihook.pytest_pycollect_makemodule(module_path=file_path, parent=parent)


class _ByDoctests:
    """With `--doctest-modules`, the doctests of each `.by` module, collected where it is as
    pytest's own doctest plugin collects a `.py` module's, which it looks for alone. a plugin of its
    own, beside the module's: a file is collected by every plugin that answers for it, once by
    each."""

    def pytest_collect_file(self, file_path, parent):
        if (
            not parent.config.option.doctestmodules
            or file_path.name == "__main__.by"
            or not _by_runner.is_program_module(file_path)
        ):
            return None
        return _ByDoctestModule.from_parent(parent, path=file_path)


class _ByDoctestModule(DoctestModule):
    """The doctests of a `.by` module, each example at the `.by` line it is on.

    pytest names an example's line by the line doctest found its docstring's quotes on and the
    line of the docstring's value the example is on, which in python start on one line. A `.by`
    docstring can be dedented (see basedpython's dedented strings), whose value starts on the
    line after its quotes. So each example is at the `.by` line of the text its line of the value
    starts with, which the transpile's literal python reads the value from has copied."""

    def collect(self):
        __tracebackhide__ = True
        for item in super().collect():
            test = getattr(item, "dtest", None)
            lines = None if test is None or test.lineno is None else _value_lines(test)
            if lines is not None:
                for example in test.examples:
                    line = lines[example.lineno] if example.lineno < len(lines) else None
                    if line is not None:
                        example.lineno = line - 1 - test.lineno
            yield item


def _value_lines(test):
    """The `.by` line each line of the value of the docstring of `test` starts on, 1-based, `None`
    for one that starts with no text of the `.by`'s: read off the docstring of the module's
    transpile at the `.by` line doctest found its quotes on. `None` when the transpile holds no
    one docstring there."""
    transpile = _by_runner.transpile_of(test.filename)
    if transpile is None:
        return None
    with open(transpile, "rb") as handle:
        source = handle.read().decode("utf-8")
    found = [
        node.body[0].value
        for node in ast.walk(ast.parse(source))
        if isinstance(node, (ast.Module, ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef))
        and node.body
        and isinstance(node.body[0], ast.Expr)
        and isinstance(node.body[0].value, ast.Constant)
        and isinstance(node.body[0].value.value, str)
        and _by_runner.project_location(transpile, node.body[0].value.lineno)[1]
        == test.lineno + 1
    ]
    if len(found) != 1:
        return None
    literal = found[0]
    starts = _value_starts(
        ast.get_source_segment(source, literal), literal.lineno, literal.col_offset
    )
    # one literal holds a line of the value for each line break in the value
    if starts is None or len(starts) != literal.value.count("\n") + 1:
        return None
    return [_by_runner.project_line(transpile, line, column) for line, column in starts]


# an escape of a python string literal that is not raw
_ESCAPE = re.compile(
    r"\\(?:[0-7]{1,3}|x[0-9a-fA-F]{2}|N\{[^}]*\}|u[0-9a-fA-F]{4}|U[0-9a-fA-F]{8}|.)", re.DOTALL
)


def _value_starts(literal, line, column):
    """Where in the source each line of the value of the python string literal `literal`, written
    from `column` of `line` on, starts, a 1-based line and a column in bytes: where the first of
    its text is written, after a line break written as itself or as an escape, and after a `\\`
    that continues the line before any of it."""
    prefix = len(literal) - len(literal.lstrip("bBfFrRtTuU"))
    quote = literal[prefix : prefix + 3]
    if quote not in ('"""', "'''"):
        quote = literal[prefix : prefix + 1]
    if not quote or len(literal) < prefix + 2 * len(quote) or not literal.endswith(quote):
        return None
    raw = "r" in literal[:prefix].lower()
    opened = prefix + len(quote)
    body = literal[opened : len(literal) - len(quote)].replace("\r\n", "\n").replace("\r", "\n")
    column += len(literal[:opened].encode("utf-8"))
    starts = [(line, column)]
    # whether any of the text of the line of the value begun last is written yet
    started = False
    index = 0
    while index < len(body):
        written = body[index]
        if written == "\\" and not raw:
            written = _ESCAPE.match(body, index).group()
        index += len(written)
        if written in ("\n", "\\\n"):
            line, column = line + 1, 0
            if written == "\n":
                starts.append((line, column))
                started = False
            elif not started:
                starts[-1] = (line, column)
            continue
        column += len(written.encode("utf-8"))
        started = True
        if len(written) > 1 and _unescaped(written) == "\n":
            starts.append((line, column))
            started = False
    return starts


def _unescaped(escape):
    # what python reads the escape `escape` as
    import codecs
    import warnings

    with warnings.catch_warnings():
        # an escape python does not know is its text, as python reads it
        warnings.simplefilter("ignore")
        return codecs.decode(escape.encode("latin-1", "backslashreplace"), "unicode_escape")


class _ByPackages:
    """A directory with an `__init__.by` collected as a package, as one with an `__init__.py` is
    to pytest, which then runs the package's `setup_module` before its tests and its
    `teardown_module` after them."""

    @pytest.hookimpl(tryfirst=True)
    def pytest_collect_directory(self, path, parent):
        if (path / "__init__.py").is_file() or not _by_runner.is_program_module(
            path / "__init__.by"
        ):
            return None
        return _ByPackage.from_parent(parent, path=path)


class _ByPackage(pytest.Package):
    """A package of the program whose initializer is an `__init__.by`, which pytest's own
    `Package` reads as it reads an `__init__.py`."""

    def setup(self):
        __tracebackhide__ = True
        from _pytest.python import (
            _call_with_optional_argument,
            _get_first_non_fixture_func,
            importtestmodule,
        )

        init_mod = importtestmodule(self.path / "__init__.by", self.config)
        setup_module = _get_first_non_fixture_func(init_mod, ("setUpModule", "setup_module"))
        if setup_module is not None:
            _call_with_optional_argument(setup_module, init_mod)
        teardown_module = _get_first_non_fixture_func(
            init_mod, ("tearDownModule", "teardown_module")
        )
        if teardown_module is not None:
            import functools

            self.addfinalizer(
                functools.partial(_call_with_optional_argument, teardown_module, init_mod)
            )


@pytest.hookimpl(tryfirst=True)
def pytest_load_initial_conftests(early_config):
    # before pytest loads a `conftest`, the first of which can be a `.by`
    _read_packages_as_the_program_does()
    _import_packages_as_the_program_does()
    _load_by_conftests(early_config.pluginmanager)


def _read_packages_as_the_program_does():
    """Has pytest take a directory the program run in place imports as a package for one, as it
    takes one with an `__init__.py`: a build writes one there, and pytest imports a test module or
    a `conftest` by the name its packages give it.

    pytest asks `resolve_package_path` which package a file is in, and what answers in its place
    is pytest's own rule, with a package of the program's counted as one."""
    import _pytest.config
    import _pytest.pathlib

    def resolve_package_path(path):
        result = None
        for parent in itertools.chain((path,), path.parents):
            if parent.is_dir():
                if not (
                    (parent / "__init__.py").is_file() or _by_runner.is_package_in_place(parent)
                ):
                    break
                if not parent.name.isidentifier():
                    break
                result = parent
        return result

    _pytest.pathlib.resolve_package_path = resolve_package_path
    _pytest.config.resolve_package_path = resolve_package_path


def _import_packages_as_the_program_does():
    """Has pytest's `importlib` import mode import a module of the program run in place as the
    program imports it, as it imports a `.py` one.

    pytest imports a module by the spec a finder of `sys.meta_path` answers for its path, or by
    the one it makes of the file by its suffix, which it has none for when it is a `.by`. While it
    imports a module of the program, a finder at the head of `sys.meta_path` answers its name with
    the program's spec of it.

    pytest imports a package by its `__init__.py`, and one without by its directory, a namespace
    package. A package of the program is imported by its directory, its `__init__.by` among them,
    which pytest would read as a module in the package's directory, and the program's spec of it
    stands for the directory as a namespace package's does."""
    import _pytest.pathlib

    import_path = _pytest.pathlib.import_path
    import_module_using_spec = getattr(_pytest.pathlib, "_import_module_using_spec", None)
    matches = getattr(_pytest.pathlib, "spec_matches_module_path", None)

    def by_import_path(path, *, mode=_pytest.pathlib.ImportMode.prepend, **options):
        __tracebackhide__ = True
        path = pathlib.Path(path)
        if (
            _pytest.pathlib.ImportMode(mode) is _pytest.pathlib.ImportMode.importlib
            and path.name == "__init__.by"
            and _by_runner.is_program_module(path)
        ):
            path = path.parent
        return import_path(path, mode=mode, **options)

    def by_import_module_using_spec(module_name, module_path, *location, **options):
        __tracebackhide__ = True
        spec = _by_runner.module_spec_at(module_name, module_path)
        if spec is None:
            return import_module_using_spec(module_name, module_path, *location, **options)
        finder = _ModuleAt(spec)
        sys.meta_path.insert(0, finder)
        try:
            return import_module_using_spec(module_name, module_path, *location, **options)
        finally:
            sys.meta_path.remove(finder)

    def spec_matches_module_path(module_spec, module_path):
        directory = _by_runner.package_directory(module_spec)
        if directory is not None:
            return pathlib.Path(directory) == module_path
        return matches(module_spec, module_path)

    # each module of pytest's that imports a package's initializer by its path: a test module,
    # and a doctest module, through `importtestmodule` from pytest 8.1
    for name in ("_pytest.pathlib", "_pytest.python", "_pytest.doctest"):
        module = sys.modules.get(name)
        if getattr(module, "import_path", None) is import_path:
            module.import_path = by_import_path
    # pytest 8.0 imports a module in `import_path` itself, and looks for it in the directory
    # it is in, which python's finders answer for a `.by` as they do for a `.py`
    if import_module_using_spec is not None:
        _pytest.pathlib._import_module_using_spec = by_import_module_using_spec
    if matches is not None:
        _pytest.pathlib.spec_matches_module_path = spec_matches_module_path


class _ModuleAt:
    """A finder that answers the name of the module of the program pytest is importing with the
    program's spec of it, and no other name."""

    def __init__(self, spec):
        self._spec = spec

    def find_spec(self, fullname, path=None, target=None):
        return self._spec if fullname == self._spec.name else None


def _load_by_conftests(pluginmanager):
    """Has pytest load a `conftest.by` of the program run in place where it loads a `conftest.py`,
    with the `conftest.py` in its directory, which it looks for alone.

    Each is registered under the name of the `conftest.py` a build writes for it, which is how
    pytest knows a conftest's fixtures are for the tests in its directory and below."""
    load = getattr(pluginmanager, "_loadconftestmodules", None)
    if load is None:
        if any(os.path.basename(path) == "conftest.by" for path in _by_runner._BY_SOURCES):
            raise pytest.UsageError(
                f"`by run` loads a `conftest.by` with pytest 8 or later, and this is "
                f"pytest {pytest.__version__}"
            )
        return
    consider = pluginmanager.consider_conftest

    def consider_conftest(conftestmodule, registration_name):
        __tracebackhide__ = True
        if os.path.basename(registration_name) == "conftest.by":
            registration_name = _stands_for(registration_name)
        consider(conftestmodule, registration_name=registration_name)

    def loadconftestmodules(path, importmode, rootpath, **options):
        __tracebackhide__ = True
        directory = pluginmanager._get_directory(path)
        searched = pluginmanager._noconftest or directory in pluginmanager._dirpath2confmods
        load(path, importmode, rootpath, **options)
        if searched:
            return
        found = pluginmanager._dirpath2confmods[directory]
        for parent in reversed((directory, *directory.parents)):
            conftest = parent / "conftest.by"
            if not pluginmanager._is_in_confcutdir(parent) or not _by_runner.is_program_module(
                conftest
            ):
                continue
            # loaded already when the search of another directory found it
            module = pluginmanager.get_plugin(_stands_for(conftest))
            if module is None:
                module = pluginmanager._importconftest(conftest, importmode, rootpath, **options)
            if module not in found:
                found.append(module)
        # the order pytest reads a directory's conftests in: from the outermost directory in
        found.sort(key=lambda module: len(pathlib.Path(os.path.realpath(module.__file__)).parts))

    pluginmanager.consider_conftest = consider_conftest
    pluginmanager._loadconftestmodules = loadconftestmodules


def pytest_exception_interact(node, call, report):
    # an error raised while a test module is imported comes from its top level. it is
    # reported as `by run` reports an error in a program, as python prints it with
    # each frame at its `.by` line
    if not isinstance(report, pytest.CollectReport) or call.excinfo is None:
        return
    error = call.excinfo.value
    if isinstance(error, pytest.Collector.CollectError):
        # pytest words the other errors it wraps, which are kept: a module that skips
        # without `allow_module_level`, or a file imported under another's name
        error = error.__cause__
        if not isinstance(error, ImportError):
            return
    if _by_runner.runs_transpiled_code(error.__traceback__):
        report.longrepr = _Traceback(error)


class _Traceback:
    """An error as `by run` prints it, standing as a report's `longrepr`, which pytest
    writes out with `toterminal` and summarises in a line by `reprcrash.message`."""

    def __init__(self, error):
        self._text = _by_runner.format_exception(type(error), error, error.__traceback__)
        self.reprcrash = types.SimpleNamespace(
            message="".join(traceback.format_exception_only(type(error), error)).strip()
        )

    def toterminal(self, out):
        out.line(self._text.rstrip("\n"))

    def __str__(self):
        return self._text


# what a pytest-xdist worker is told of a run that is reported
_REPORTED = "by_reported"

# the playwright server whose browser the tests run in, which an IDE that owns one names
_PLAYWRIGHT_ENDPOINT = "BY_PLAYWRIGHT_ENDPOINT"


def _playwright_browser(endpoint):
    """A plugin whose `connect_options` has pytest-playwright connect to the server at `endpoint`
    where it would launch a browser."""

    @pytest.fixture(scope="session")
    def connect_options(pytestconfig):
        # a server that shares one browser serves one client at a time, so a worker of
        # pytest-xdist would wait there for another to end. the workers launch browsers of their
        # own, as pytest-playwright does where it is given nothing
        if hasattr(pytestconfig, "workerinput"):
            return None

        from playwright.sync_api import BrowserType

        # the server's address is `connect`'s first parameter, whose name depends on the version
        # of playwright
        _, address, *_ = inspect.signature(BrowserType.connect).parameters
        return {address: endpoint}

    # pytest reads a plugin's fixtures off a module or an instance, and deprecates one of the
    # session's scope that is a method of an instance
    plugin = types.ModuleType("_by_playwright")
    plugin.connect_options = connect_options
    return plugin


# the plugins of pytest-playwright and of pytest-playwright-asyncio
_PLAYWRIGHT_PLUGINS = (
    "pytest_playwright.pytest_playwright",
    "pytest_playwright_asyncio.pytest_playwright",
)


def pytest_plugin_registered(plugin, manager):
    # of the plugins that define a fixture, pytest takes the one registered last. this one comes
    # right after pytest-playwright's, so a `connect_options` of the project's own is still
    # taken, be it in a conftest or in a plugin the project names in `pytest_plugins`. pytest
    # calls this for the plugins registered before this file as well
    endpoint = os.environ.get(_PLAYWRIGHT_ENDPOINT)
    if (
        endpoint
        and getattr(plugin, "__name__", None) in _PLAYWRIGHT_PLUGINS
        and not manager.has_plugin("_by_playwright")
    ):
        manager.register(_playwright_browser(endpoint), "_by_playwright")


def pytest_configure(config):
    # pytest's doctest plugin, which `-p no:doctest` leaves out with its `--doctest-modules`
    if config.pluginmanager.has_plugin("doctest"):
        config.pluginmanager.register(_ByDoctests(), "_by_doctests")
    config.pluginmanager.register(_ByPackages(), "_by_packages")
    worker = getattr(config, "workerinput", None)
    try:
        reports = _by_teamcity.asked_for() if worker is None else _REPORTED in worker
    except ValueError as error:
        raise pytest.UsageError(str(error)) from None
    if not reports:
        return
    names = _Names(config)
    comparisons = _Comparisons()
    config.pluginmanager.register(comparisons, "_by_comparisons")
    config.pluginmanager.register(_PrettyPrinted(comparisons), "_by_pretty_printed")
    config.pluginmanager.register(_Reasons(), "_by_reasons")
    _read_the_frames_pytest_reports()
    _read_what_pytest_hides()
    _read_pytest_s_cuts()
    if _GROUP is not None:
        _read_what_python_s_text_shows()
    _record_the_pieces_of_test_ids()
    config.pluginmanager.register(_Details(config, comparisons), "_by_details")
    # a pytest-xdist worker sends its reports to the pytest that started it, which writes
    # the messages: it is the one whose output the IDE reads
    if worker is not None:
        config.pluginmanager.register(_Described(names), "_by_described")
    else:
        config.pluginmanager.register(_TeamCity(config, names, comparisons), "_by_teamcity")


# a run that names its tests by node id, as an IDE runs the tests it shows, starts no more
# pytest-xdist workers than it names tests, and one that names one test runs it with none, as
# `-n 0` runs it. pytest-xdist turns `-n` into its workers in its `pytest_cmdline_main`, asking
# `pytest_xdist_auto_num_workers` for `auto` and `logical`, so a number is cut before that runs,
# and what the hook answers as it answers. what the node ids select is known only once the
# tests are collected, which pytest-xdist leaves to its workers: a node id of a parametrized
# test counts as one, as VS Code's test runner counts it


@pytest.hookimpl(wrapper=True)
def pytest_cmdline_main(config):
    named = _named_tests(config)
    workers = getattr(config.option, "numprocesses", None)
    if named is not None and isinstance(workers, int):
        config.option.numprocesses = _workers_for(workers, named)
    return (yield)


@pytest.hookimpl(wrapper=True, optionalhook=True)
def pytest_xdist_auto_num_workers(config):
    workers = yield
    named = _named_tests(config)
    return workers if named is None else _workers_for(workers, named)


def _named_tests(config):
    """How many tests a run that names its tests by node id names, on its command line, in
    `addopts` or in `PYTEST_ADDOPTS`, or `None` for any other run, for a pytest-xdist worker,
    and for a run of `--dist each`, which runs every test in every worker."""
    if (
        hasattr(config, "workerinput")
        or getattr(config.option, "dist", None) == "each"
        or config.args_source is not pytest.Config.ArgsSource.ARGS
        or not all("::" in argument for argument in config.args)
    ):
        return None
    return len(config.args)


def _workers_for(workers, named):
    # one test runs where `-n 0` runs it, and a run asked for one worker for more keeps it
    return 0 if named == 1 else min(workers, named)


class _Names:
    """What the project calls a test, and where in it the test is: what a message says of it."""

    def __init__(self, config):
        self._config = config
        # each suite's own, which its every test is in
        self._suite = pytest.StashKey()

    def of_item(self, item, nodeid=None):
        suites = _suites(item)
        outside = _outside(suites)
        return {
            "name": _plain(item.name),
            "id": outside + item.nodeid,
            # what pytest is given to run it again
            "nodeid": outside + (item.nodeid if nodeid is None else nodeid),
            "location": self._test_location(item.location),
            "suites": [self._of_suite(suite, _suite_id(suite, outside)) for suite in suites],
            "params": self._params(item),
        }

    @staticmethod
    def _params(item):
        # what the test is parametrized with, a piece of its id at a time, in the id's order: the
        # names each piece parametrizes it by, the id pytest made of it, and whether pytest passes
        # their values to fixtures (see `_record_the_pieces_of_test_ids`). `None` where it could
        # not be told
        try:
            callspec = getattr(item, "callspec", None)
            if callspec is None:
                return []
            pieces = getattr(callspec, "_by_pieces", None)
            ids = list(callspec._idlist)
            if pieces is None or len(pieces) != len(ids):
                return None
            return [
                {
                    "names": [_plain(name) for name in names],
                    "id": _plain(piece_id),
                    **({"fixture": True} if fixture else {}),
                }
                for (names, fixture), piece_id in zip(pieces, ids)
            ]
        except _STOPPING:
            raise
        except BaseException:
            return None

    def _of_suite(self, suite, suite_id):
        known = suite.stash.get(self._suite, None)
        if known is not None:
            return known
        if isinstance(suite, pytest.File):
            name = _by_teamcity.file_name(suite.path)
            location = _by_teamcity.location(suite.path)
        else:
            name = _plain(suite.name)
            # only a collector of python says where it is
            path, line = suite.path, None
            if hasattr(suite, "reportinfo"):
                path, line, _ = suite.reportinfo()
            line = None if line is None else line + 1
            location = _by_teamcity.location(path, line)
        suite.stash[self._suite] = known = (suite_id, name, location)
        return known

    def of_report(self, report, location):
        """The same of a report that does not say it, by the node id alone: one of a worker this
        plugin is not loaded in, or pytest-xdist's of a test its worker died setting up."""
        nodeid = report.nodeid
        if self._config.getoption("dist", None) == "loadgroup":
            # pytest-xdist writes a test's group on the end of its node id
            named = max(nodeid.rfind("::"), nodeid.rfind("]")) + 1
            nodeid = nodeid[:named] + nodeid[named:].partition("@")[0]
        file, _, inside = nodeid.partition("::")
        # what a test is parametrized with is in brackets, and can hold a `::` of its own
        inside, bracket, parameters = inside.partition("[")
        *nested, name = inside.split("::")
        path = os.path.join(self._config.rootpath, file)
        in_file = _by_teamcity.location(path)
        suites = [(file, _by_teamcity.file_name(path), in_file)]
        for depth, suite in enumerate(nested):
            suites.append(("::".join((file, *nested[: depth + 1])), suite, in_file))
        return {
            "name": (name or file) + bracket + parameters,
            "id": report.nodeid,
            "nodeid": nodeid,
            "location": self._test_location((*(location or ()), None, None)[:2], file),
            "suites": suites,
        }

    def _test_location(self, location, file=""):
        path, line = location[:2]
        return _by_teamcity.location(
            os.path.join(self._config.rootpath, path or file), None if line is None else line + 1
        )


# while pytest parametrizes a test, the `indirect` it was asked to: which names pass their values
# to fixtures, `None` where it could not be told
_PARAMETRIZING = []


def _record_the_pieces_of_test_ids():
    """Has each callspec pytest makes say, of each piece of the id it gives its test, which names
    the piece parametrizes the test by, and whether pytest passes their values to fixtures, as it
    does a parametrized fixture's and those `indirect=` names. pytest makes a piece each time it
    parametrizes a test, as it makes a callspec of the one before, and keeps the piece's id alone.
    A callspec of which it could not be told keeps none, and its test's `params` are `null`."""
    found = vars(_pytest.python)
    # pytest 9 renamed `CallSpec2`, and warns of the old name
    callspec_class = found.get("CallSpec") or found.get("CallSpec2")
    setmulti = callspec_class.setmulti
    if getattr(setmulti, "_by_records", False):
        return
    parametrize = _pytest.python.Metafunc.parametrize
    signature = inspect.signature(parametrize)

    def recording_parametrize(self, *args, **kwargs):
        __tracebackhide__ = True
        try:
            indirect = signature.bind(self, *args, **kwargs).arguments.get("indirect", False)
        except Exception:
            indirect = None
        _PARAMETRIZING.append(indirect)
        try:
            return parametrize(self, *args, **kwargs)
        finally:
            _PARAMETRIZING.pop()

    def recording_setmulti(self, *args, **kwargs):
        __tracebackhide__ = True
        made = setmulti(self, *args, **kwargs)
        try:
            pieces = getattr(self, "_by_pieces", ())
            # a piece pytest hides adds nothing to the id
            if len(made._idlist) > len(self._idlist):
                names = tuple(kwargs["argnames"])
                indirect = _PARAMETRIZING[-1] if _PARAMETRIZING else None
                fixture = indirect is True or (
                    isinstance(indirect, (list, tuple)) and all(name in indirect for name in names)
                )
                pieces = (*pieces, (names, fixture))
            if len(pieces) == len(made._idlist):
                object.__setattr__(made, "_by_pieces", pieces)
        except Exception:
            pass
        return made

    recording_setmulti._by_records = True
    callspec_class.setmulti = recording_setmulti
    _pytest.python.Metafunc.parametrize = recording_parametrize


def _suites(item):
    # the collectors from the file down: no directory or package
    chain = item.listchain()[:-1]
    files = [index for index, node in enumerate(chain) if isinstance(node, pytest.File)]
    return chain[files[-1] :] if files else []


def _outside(suites):
    # what the node ids in a file named on the command line go without when it is outside the
    # root directory, where pytest gives the file none
    return "" if not suites or suites[0].nodeid else os.fspath(suites[0].path)


def _suite_id(suite, outside):
    return outside + suite.nodeid


def _plain(name):
    # a pytest-xdist worker can send no subclass of `str`
    return str.__str__(name) if isinstance(name, str) else str(name)


class _Comparisons:
    """Puts on the report of a phase that failed in an `==` what the two sides were: as the standard
    messages write them, `by_comparison`, and, where pytest's full diff wrote them, one item a
    line, as it wrote them, `by_compared` (see `_PrettyPrinted`), the left side as a python
    literal, `by_actual_literal` (see `_literal_text`), and where the right side is written,
    `by_right_range` (see `_Sources`). The sides of values whose writing calls no code of the
    test's are written as the assertion fails, before a `finally` of the test can change them,
    and others as the test is reported (see `_formatting`).

    It also tells, of an assertion whose one explained comparison pytest cut the explanation of,
    its explanation without the lines pytest's cut added (see `_Cuts` and `untruncated`)."""

    def __init__(self):
        # each comparison an assertion failing in the phase running explained, of any operator,
        # which the report of the phase matches to the assertion it failed in
        self._compared = []
        # what pytest's rewrite of the assertion that failed last in the phase running formatted
        # its message of, and the message, as `(explanation, formatted)`
        self._formatted = None
        # of the report last made, its exception, the lines of its message, and the lines of its
        # message without those pytest's cut of an explanation added, `(value, lines, kept)` (see
        # `_cut_of`)
        self._cut = None
        # what each report of the test last reported on compared, by its phase
        self._item = None
        self._found = {}
        # where the right side of each `==` that failed is written
        self._sources = _Sources()

    # pytest's rewrite of an assertion explains each comparison by `_reprcompare`, which pytest
    # sets for each test, and formats the message of an assertion that failed by
    # `_format_explanation`: each is read as the test runs, and put back as it was after it
    @pytest.hookimpl(wrapper=True)
    def pytest_runtest_protocol(self, item, nextitem):
        explain = _ASSERTION_UTIL._reprcompare
        format_ = _REWRITE._format_explanation
        if explain is not None and _CUT_STEP is not None:
            _ASSERTION_UTIL._reprcompare = _Explaining(explain)
        _REWRITE._format_explanation = _Formatting(self, format_)
        try:
            return (yield)
        finally:
            _ASSERTION_UTIL._reprcompare = explain
            _REWRITE._format_explanation = format_

    def _formatting(self, explanation, formatted, frame):
        # the sides of the one comparison the assertion that failed explained, if it is an `==`
        # of two values made of the types `_literal_text` writes alone, within its bounds, written
        # as the standard messages write them before a `finally` of the test can change them:
        # `pprint` calls no code of the test's writing them. a side of any other value is
        # written as the test is reported, as an assertion whose failure is caught is never
        # reported, and nothing more is called of it. where pytest calls a plugin's
        # `pytest_assertion_pass` it formats the message of an assertion that held too, which
        # is not told apart here, so the report writes them
        self._formatted = (explanation, formatted)
        compared = self._compared
        if (
            len(compared) == 1
            and compared[0].op == "=="
            and compared[0].frame is frame
            and compared[0].line == frame.f_lineno
            and _ASSERTION_UTIL._assertion_pass is None
        ):
            record = compared[0]
            # the left side was read as it was explained, its text `actual` there where it is
            # one of these values
            if record.actual is not None and _literal_within_bounds(record.right):
                record.told["sides"] = _by_teamcity.shown(record.left, record.right)

    def untruncated(self, value, explanation):
        """The lines of `explanation`, the lines of pytest's crash text of the exception `value`
        the report last made failed with, without those pytest's cut of the explanation of the
        comparison the assertion explained added, or `None` where pytest cut none or that cannot
        be told exactly (see `_cut_of`)."""
        if self._cut is None or self._cut[0] is not value:
            return None
        _, lines, kept = self._cut
        # pytest's crash text is the exception's message after its type's name, which it can
        # leave out, and its notes, each line of the message as it is, and the text's end
        # without whitespace
        count = len(lines)
        if (
            len(explanation) < count
            or not explanation[0].endswith(lines[0])
            or explanation[1:count] != lines[1:count]
        ):
            return None
        head = explanation[0][: len(explanation[0]) - len(lines[0])]
        untruncated = [head + kept[0], *kept[1:], *explanation[count:]]
        if untruncated[-1] != untruncated[-1].rstrip():
            return None
        return untruncated

    def pytest_assertrepr_compare(self, config, op, left, right):
        # pytest's rewrite of an assertion explains each comparison in it, of every operator and
        # whether it held or not, the comparison of the assertion's own last: each is recorded,
        # so that one is told the assertion's own only where it was the one explained
        # the frame of the assertion: the first that is neither pytest's nor pluggy's
        frame = _getframe(1)
        pair = None
        while frame is not None and (
            frame.f_code is _EXPLAINING
            or frame.f_globals.get("__name__", "").startswith(("_pytest.", "pluggy."))
        ):
            if frame.f_code is _CALL_REPRCOMPARE:
                pair = _pair_explained(frame, left, right)
            frame = frame.f_back
        if frame is None:
            return None
        record = _Compared(
            frame=frame,
            line=frame.f_lineno,
            lasti=frame.f_lasti,
            left=left,
            right=right,
            printed={},
            pair=pair,
            op=op,
            # the text of the left side of an `==` as pytest explains it, before a `finally` of
            # the test can change it, which is read back only of the comparison reported
            actual=_literal_text(left) if op == "==" else None,
            told={},
        )
        # pytest's cut of the explanation is read of the comparison the running context is
        # explaining (see `_Explaining`)
        cuts = _EXPLAINING_CUTS.get()
        if cuts is not None:
            cuts.records.append(record)
        # an assertion explains each comparison it failed in, one call each; a
        # comparison it has explained already is the assertion failing again
        if (
            self._compared
            and self._compared[-1].frame is frame
            and self._compared[-1].line == frame.f_lineno
            and all(previous.lasti != frame.f_lasti for previous in self._compared)
        ):
            self._compared.append(record)
        else:
            self._compared = [record]
        return None

    # what an assertion explained before a phase starts, or in a phase that has not been reported,
    # is no assertion of the phase
    @pytest.hookimpl(tryfirst=True)
    def pytest_runtest_setup(self, item):
        self._compared, self._formatted = [], None

    @pytest.hookimpl(tryfirst=True)
    def pytest_runtest_call(self, item):
        self._compared, self._formatted = [], None

    @pytest.hookimpl(tryfirst=True)
    def pytest_runtest_teardown(self, item, nextitem):
        self._compared, self._formatted = [], None

    @pytest.hookimpl(wrapper=True, tryfirst=True)
    def pytest_runtest_makereport(self, item, call):
        compared, self._compared = self._compared, []
        formatted, self._formatted = self._formatted, None
        self._cut = None
        report = yield
        with _Untold():
            self._cut = self._cut_of(compared, formatted, call)
        comparison = self._comparison(compared, call, item)
        if call.when == "setup" or self._item is not item:
            self._item, self._found = item, {}
        self._found.setdefault(call.when, []).append(comparison)
        if comparison is not None and report is not None:
            # a report of a plugin's own need not take it
            with contextlib.suppress(AttributeError):
                for said, sides in comparison.items():
                    if sides is not None:
                        setattr(report, said, sides)
        return report

    def of(self, report, item, said="by_comparison"):
        # a report a plugin made in place of the one it was put on is the one of its phase,
        # when the phase was reported once
        ours = item is not None and item is self._item
        found = self._found.get(report.when, []) if ours else []
        only = found[0] if len(found) == 1 else None
        return getattr(report, said, None if only is None else only[said])

    def _decided(self, compared, call):
        # the comparison of the assertion that failed the phase, of any operator, which it is
        # only when it was the one comparison that assertion explained: of `a == b or c == d`
        # neither is, and of `str(a == b) == c < d` neither is
        if call.excinfo is None or not isinstance(call.excinfo.value, AssertionError):
            return None
        tb = call.excinfo.value.__traceback__
        while tb is not None and tb.tb_next is not None:
            tb = tb.tb_next
        if (
            tb is not None
            and len(compared) == 1
            and compared[0].frame is tb.tb_frame
            and compared[0].line == tb.tb_lineno
        ):
            return compared[0]
        return None

    def _cut_of(self, compared, formatted, call):
        """The message of the exception the phase failed with, and the message pytest formats
        of the same text without the lines its cut of the explanation of the one comparison the
        assertion explained added, as `(value, lines, kept)`, the exception and the lines of
        each, or `None` where pytest cut none or that cannot be told exactly.

        It is told of an assertion whose message is the one `_Formatting` saw pytest format, held
        by the exception as it is, an `AssertionError` itself, and which explained one
        comparison, whose explanation, as `_Cuts` saw it, the text pytest formatted holds once:
        of an assertion explaining another besides, the text of one can be left out of the
        message, as of `str(a == b) == c`, and the text of the other could hold it. pytest's
        formatting writes each line of an explanation after its first as a line of its own, in
        its order, so the message without the lines is the message less those lines, what the
        text has after the explanation, as the `)` of `(x and a == b)`, then following the last
        line the cut kept."""
        record = self._decided(compared, call)
        said = None if record is None else record.told.get("explained")
        if said is None or formatted is None:
            return None
        value = call.excinfo.value
        explanation, message = formatted
        if type(value) is not AssertionError:
            return None
        args = value.args
        if len(args) != 1 or args[0] is not message:
            return None
        whole, kept = said
        if explanation.count(whole) != 1:
            return None
        lines = message.split("\n")
        kept_lines = _format_explanation(explanation.replace(whole, kept)).split("\n")
        if len(lines) - len(kept_lines) != whole.count("\n") - kept.count("\n"):
            return None
        return (value, lines, kept_lines)

    def _comparison(self, compared, call, item):
        # nor is the comparison of `a == b < c` the assertion's once it fails at the `<`
        record = self._decided(compared, call)
        if record is not None and record.op == "==":
            printed = record.printed
            full = None
            if "left" in printed and "right" in printed:
                full = _by_teamcity.shown(printed["left"], printed["right"])
            if "sides" in record.told:
                sides = record.told["sides"]
            else:
                sides = _by_teamcity.shown(record.left, record.right)
            return {
                "by_comparison": sides,
                "by_compared": full,
                "by_actual_literal": _actual_literal(record.left, record.actual),
                "by_right_range": self._sources.right_range(
                    item, record.frame, record.lasti, record.pair
                ),
            }
        return None


# what `_Comparisons` records of a comparison an assertion explained: the assertion's frame, the
# line and instruction it was explained at, its two sides, what pytest's full diff wrote of each,
# which `_PrettyPrinted` fills in, which pair of a chained comparison the two sides are, its
# operator, the text of the left side of an `==` as a literal (see `_literal_text`), and what is
# told of it as it is explained and as its assertion fails, `told`: where they are told then,
# the two sides as the standard messages write them, `sides` (see `_Comparisons._formatting`),
# and where pytest cut its explanation, the text the assertion's message is formatted of holds of
# the explanation and what it holds of the lines pytest kept, `explained` (see `_Cuts`)
_Compared = collections.namedtuple(
    "_Compared",
    ("frame", "line", "lasti", "left", "right", "printed", "pair", "op", "actual", "told"),
)


# what explaining a comparison and formatting the message of a failed assertion take of pytest,
# bound as the plugin is loaded. pytest's formatting of a message is a function of its text alone,
# which calls no code of the test's
_ASSERTION_UTIL = _pytest.assertion.util
_REWRITE = _pytest.assertion.rewrite
_TRUNCATE = _pytest.assertion.truncate
_format_explanation = _pytest.assertion.util.format_explanation

# pytest's cut of the explanation of a comparison, `_truncate_explanation`, answers the very list
# of lines it was given where it cuts none, and otherwise a new list, of the lines it kept and then
# the lines it adds, a blank line and one saying it cut. pytest's `callbinrepr` puts in the message
# what a step that cuts by it answers: on pytest 9.2 `materialize_with_truncation`, beside which
# pytest names how many lines the cut adds, and on pytest 8.0 to 9.1 `truncate_if_required`, whose
# cut adds two. `_CUT_STEP` is the step's name, or `None` of a pytest that has neither, whose cut
# is not told. what pytest's module defines of each as it is imported is held here: a cut or step
# a plugin put in their place is read as none of pytest's, whatever it answers
_PYTEST_S_CUT = vars(_TRUNCATE).get("_truncate_explanation")
if _PYTEST_S_CUT is None:
    _CUT_STEP = _CUT_ADDS = None
elif "materialize_with_truncation" in vars(_TRUNCATE):
    _CUT_STEP = "materialize_with_truncation"
    _CUT_ADDS = vars(_TRUNCATE).get("TRUNCATION_FOOTER_LINES")
    if type(_CUT_ADDS) is not int:
        _CUT_STEP = _CUT_ADDS = None
elif "truncate_if_required" in vars(_TRUNCATE):
    _CUT_STEP, _CUT_ADDS = "truncate_if_required", 2
else:
    _CUT_STEP = _CUT_ADDS = None
_PYTEST_S_STEP = None if _CUT_STEP is None else vars(_TRUNCATE)[_CUT_STEP]

# the `_Cuts` of the comparison the running thread, or task, is explaining, which the cut and the
# step read as pytest calls them (see `_read_pytest_s_cuts`)
_EXPLAINING_CUTS = contextvars.ContextVar("_by_explaining_cuts", default=None)


def _read_pytest_s_cuts():
    """Has pytest's cut and step say what they answer, while a comparison is being explained, to
    its `_Cuts`, each put in pytest's module once, in the place of what is there as the plugin is
    configured. Neither reads anything where no comparison is being explained, in a thread or a
    task of its own, and what each calls is what was there before it."""
    if _CUT_STEP is None:
        return
    cut = _TRUNCATE._truncate_explanation
    if not getattr(cut, "_by_reads", False):

        def _truncate_explanation(lines, *args, **kwargs):
            __tracebackhide__ = True
            answered = cut(lines, *args, **kwargs)
            cuts = _EXPLAINING_CUTS.get()
            if cuts is not None:
                cuts.cut(cut, lines, answered)
            return answered

        _truncate_explanation._by_reads = True
        _TRUNCATE._truncate_explanation = _truncate_explanation
    step = getattr(_TRUNCATE, _CUT_STEP)
    if not getattr(step, "_by_reads", False):

        def stepping(lines, *args, **kwargs):
            __tracebackhide__ = True
            cuts = _EXPLAINING_CUTS.get()
            if cuts is not None:
                cuts.stepping()
            answered = step(lines, *args, **kwargs)
            if cuts is not None:
                cuts.stepped(step, lines, answered)
            return answered

        stepping._by_reads = True
        setattr(_TRUNCATE, _CUT_STEP, stepping)


class _Cuts:
    """What pytest's cuts of the explanation of one comparison kept, read as pytest explains it:
    of each list of lines pytest's step answered, how many of its first lines are lines pytest
    kept, the rest being those its cut added, or `None` where that is not told. A list pytest
    cut and then cut again keeps no lines its first cut added only where the second kept no more
    lines than the first: pytest 9.2 cuts the explanation its own `pytest_assertrepr_compare`
    answers, and steps through it again in `callbinrepr`, which can cut it once more. Nothing is
    told of an explanation a cut or step other than pytest's own took part in, as one a plugin put
    in their place.

    It reads the cut while pytest's `callbinrepr` runs, calling no code of the test's, and holds
    `records`, what `_Comparisons` recorded of the comparison as it was explained."""

    def __init__(self):
        self.records = []
        # by the identity of each list the step answered, the list, held so that its identity
        # is no other's, and how many of its lines pytest kept
        self._kept = {}
        # the list the cut answered last where it cut, the list the step answered last, and
        # whether a cut or step that is not pytest's took part
        self._cut = None
        self._last = None
        self._foreign = False

    def cut(self, own, lines, answered):
        if own is not _PYTEST_S_CUT:
            self._foreign = True
        elif answered is not lines:
            self._cut = answered

    def stepping(self):
        self._cut = None

    def stepped(self, own, lines, answered):
        if own is not _PYTEST_S_STEP:
            self._foreign = True
        given = self._kept.get(id(lines))
        if given is not None and given[0] is not lines:
            given = None
        if answered is self._cut:
            kept = len(answered) - _CUT_ADDS
            if given is not None and (given[1] is None or kept > given[1]):
                kept = None
            self._kept[id(answered)] = (answered, kept)
        elif given is not None:
            # a step that cuts none answers each line it was given, in its order
            self._kept[id(answered)] = (answered, given[1])
        self._last = answered

    def said(self, text):
        """What `text`, the explanation pytest's `callbinrepr` answered, puts in the text an
        assertion's message is formatted of where pytest cut it, and what it puts there of the
        lines pytest kept, or `None` where it cut none or that cannot be told. `callbinrepr`
        answers the lines the step answered last, a line break in one written as a backslash and
        an `n`, after the first each on a line of its own marked `~`, each `%` written `%%`,
        which the rewrite's `%` format of it writes `%` again."""
        if self._foreign or text is None:
            return None
        answered = self._last
        given = self._kept.get(id(answered))
        if given is None or given[0] is not answered or given[1] is None:
            return None
        lines = [line.replace("\n", "\\n") for line in answered]
        whole = "\n~".join(lines)
        if text != whole.replace("%", "%%"):
            return None
        return whole, "\n~".join(lines[: given[1]])


class _Explaining:
    """pytest's `callbinrepr`, by which the rewrite of an assertion explains a comparison of the
    test running, telling the record of the comparison what pytest cut of its explanation (see
    `_Cuts`), which is read in the running context alone."""

    def __init__(self, own):
        self._own = own

    def __call__(self, op, left, right):
        __tracebackhide__ = True
        cuts = _Cuts()
        token = _EXPLAINING_CUTS.set(cuts)
        try:
            text = self._own(op, left, right)
        finally:
            _EXPLAINING_CUTS.reset(token)
        with _Untold():
            said = cuts.said(text)
            if said is not None and len(cuts.records) == 1:
                cuts.records[0].told["explained"] = said
        return text


# the frame of `_Explaining`, which explains a comparison of the assertion in the frame it was
# called from
_EXPLAINING = _Explaining.__call__.__code__


class _Formatting:
    """pytest's formatting of the message of an assertion that failed, which it raises with,
    telling `_Comparisons` what it formatted, in the frame of the assertion."""

    def __init__(self, comparisons, own):
        self._comparisons = comparisons
        self._own = own

    def __call__(self, explanation):
        __tracebackhide__ = True
        formatted = self._own(explanation)
        with _Untold():
            self._comparisons._formatting(explanation, formatted, _getframe(1))
        return formatted


class _PrettyPrinted:
    """Keeps what pytest's full diff of a failing `==` wrote of each side, one item a line, which
    it writes with `-v` and on CI: what pytest's pretty printer answers for the two sides while
    pytest explains the comparison. Nothing is written that pytest did not write."""

    def __init__(self, comparisons):
        self._comparisons = comparisons

    @pytest.hookimpl(wrapper=True)
    def pytest_assertrepr_compare(self, config, op, left, right):
        __tracebackhide__ = True
        if op != "==":
            return (yield)
        printed = {}
        # pytest 9 writes each side as lines, and pytest 8 as text
        owns = {
            name: getattr(PrettyPrinter, name)
            for name in ("pformat", "pformat_lines")
            if hasattr(PrettyPrinter, name)
        }

        def recording(name):
            own = owns[name]

            def written(printer, value, *args, **kwargs):
                __tracebackhide__ = True
                text = own(printer, value, *args, **kwargs)
                shown = text if isinstance(text, str) else "\n".join(text)
                for side, compared in (("left", left), ("right", right)):
                    if value is compared:
                        printed.setdefault(side, shown)
                return text

            return written

        for name in owns:
            setattr(PrettyPrinter, name, recording(name))
        try:
            return (yield)
        finally:
            for name, own in owns.items():
                setattr(PrettyPrinter, name, own)
            compared = self._comparisons._compared
            if compared and compared[-1].left is left and compared[-1].right is right:
                compared[-1].printed.update(printed)


# what reporting a test lets through of what it raises, which stops the run as it would anywhere
# else in pytest: ctrl-c, and `sys.exit()`, as pytest's own `saferepr` lets them through. anything
# else, an exception of the test's own code the reporter calls or `pytest.fail()`, `pytest.skip()`
# and `pytest.exit()` of it, leaves out what was being told, and the run goes on
_STOPPING = (KeyboardInterrupt, SystemExit)


class _Untold:
    """Leaves out what the block it guards was telling where it raises, but what `_STOPPING`
    names."""

    def __enter__(self):
        return self

    def __exit__(self, kind, error, tb):
        return kind is not None and not issubclass(kind, _STOPPING)


# what pytest's rewrite of an assertion explains a comparison by, called with each pair of the
# comparison, which explains the first pair that failed, or the last where none did
_CALL_REPRCOMPARE = getattr(
    getattr(_pytest.assertion.rewrite, "_call_reprcompare", None), "__code__", None
)


def _pair_explained(frame, left, right):
    """Which pair of a comparison the frame `frame` of pytest's `_call_reprcompare` explains, `0`
    for `a == b` and `1` for `b == c` of `a == b == c`: the one it stopped at, whose two values are
    `left` and `right`. `None` where that is not what the frame holds."""
    try:
        held = frame.f_locals
        index, values = held.get("i"), held.get("each_obj")
    except _STOPPING:
        raise
    except BaseException:
        return None
    if (
        type(index) is int
        and type(values) is tuple
        and 0 <= index < len(values) - 1
        and values[index] is left
        and values[index + 1] is right
    ):
        return index
    return None


# what the place of a right side is told with, bound as the plugin is loaded: the place is told
# while the test's patches are in place, as `monkeypatch.setattr(builtins, "open", ...)` makes one
_open, _walk, _iter_child_nodes = open, ast.walk, ast.iter_child_nodes
_catch_warnings, _simplefilter = warnings.catch_warnings, warnings.simplefilter
_decode_source = importlib.util.decode_source
_BOM = codecs.BOM_UTF8
_ASSERT, _COMPARE, _EQ, _NAMED = ast.Assert, ast.Compare, ast.Eq, ast.NamedExpr
_LOOPS = (ast.For, ast.AsyncFor, ast.While)
_FUNCTIONS = (ast.FunctionDef, ast.AsyncFunctionDef)
_LAMBDA = ast.Lambda
_CODE_TYPE = types.CodeType
_POSITIONED = hasattr(_CODE_TYPE, "co_positions")
# python 3.9 has `co_lnotab` alone, and python 3.10 and older no exception table
_LINE_TABLE = "co_linetable" if hasattr(_CODE_TYPE, "co_linetable") else "co_lnotab"
_EXCEPTION_TABLED = hasattr(_CODE_TYPE, "co_exceptiontable")
_get_instructions = dis.get_instructions
# python 3.14 and later key a slice among the constants of a code object by what it holds
_SLICE_KEYED = sys.version_info >= (3, 14)

# where `_Sources` tells the right side of a comparison is written: the path of its file, its
# 1-based first and last lines, the utf-16 columns it starts at on the first and ends before on
# the last, from 0, whether it is a literal (see `_literal_node`), `None` where that is not told,
# as of a pair before a chain's last, and whether the assertion is repeated and in the test's own
# function (see `_placed`), each `None` where that is not told. a pytest-xdist worker sends it as
# a tuple
_RightRange = collections.namedtuple(
    "_RightRange", ("path", "line", "end_line", "start", "end", "literal", "repeated", "in_test")
)

# how many files `_Sources` keeps what it compiled of
_SOURCES_KEPT = 8

# what `_fingerprint` digests with, bound as the plugin is loaded, as the place of a right side is
# told while the test's patches are in place
_sha256 = _by_runner._SHA256


class _Sources:
    """Where the right side of the `==` an assertion failed in is written, for an IDE to write the
    actual value over: in the file the assertion is in, the `.by` of a `.by` module, as a
    `_RightRange`.

    It is told only where it can be told exactly, of an assertion `assert <left> == <right>`, or of
    a chained comparison whose pair pytest explains is an `==`, in the file of the test's own
    function, and otherwise is `None`, as for a right side holding a `:=`, which writing over would
    take a name's binding away. The file is read as it is now, parsed, and compiled again as pytest
    compiled it, which calls no code of the test's, and the place is told only when that compiles
    to the code that failed: a file whose code has changed since it was imported has none, and one
    of which only a comment has has the place in the file as it is now. A file is read again when
    its size, times or inode have changed since it was last read, and compiled again when what it
    holds has."""

    def __init__(self):
        # what each file was found to hold and compile to, by its path, the one asked of last at the
        # end
        self._compiled = {}

    def right_range(self, item, frame, lasti, pair):
        """The place of the right side of the comparison of the assertion that failed in `frame`
        at the instruction `lasti`, the pair `pair` of it, `None` where it is not known which, or
        where telling it raised anything but what `_STOPPING` names."""
        try:
            return self._right_range(item, frame, lasti, pair)
        except _STOPPING:
            raise
        except BaseException:
            return None

    def _right_range(self, item, frame, lasti, pair):
        code = frame.f_code
        path = code.co_filename
        test = _test_code(item)
        if test is None or test.co_filename != path or not _isabs(path) or lasti < 0:
            return None
        # the columns of an instruction, which python says from 3.11 on
        if not _POSITIONED:
            return None
        compiled = self._compile(path, item.config)
        if compiled is None:
            return None
        asserts, codes, lines, by_span, by_lines = compiled
        # the code that failed, as compiled from the file held now
        compiled_codes, moved = codes
        found = [
            generated
            for generated in compiled_codes.get((code.co_name, code.co_firstlineno), ())
            if _same_code(moved(generated), code)
        ]
        if len(found) != 1:
            return None
        positions = list(found[0].co_positions())
        # pytest's rewrite of an assertion puts what it writes at the assertion
        at = positions[lasti // 2] if lasti // 2 < len(positions) else None
        assertion, enclosing = asserts.get(at, (None, None))
        if assertion is None or type(assertion.test) is not _COMPARE:
            return None
        tests = [
            generated
            for generated in compiled_codes.get((test.co_name, test.co_firstlineno), ())
            if _same_code(moved(generated), test)
        ]
        repeated, in_test = _placed(enclosing, tests[0] if len(tests) == 1 else None)
        ops = assertion.test.ops
        index = (0 if pair in (None, 0) else None) if len(ops) == 1 else pair
        if index is None or not 0 <= index < len(ops) or type(ops[index]) is not _EQ:
            return None
        left = assertion.test.left if index == 0 else assertion.test.comparators[index - 1]
        right = assertion.test.comparators[index]
        if any(type(node) is _NAMED for node in _walk(right)):
            return None
        span = (right.lineno, right.end_lineno, right.col_offset, right.end_col_offset)
        # the right side of a pair before a chain's last is the left side of the next pair too,
        # which writing over it would change as well: whether it is a literal is not told
        literal = _literal_node(right) if index == len(ops) - 1 else None
        if by_span is not None:
            # from the end of the left side to the end of the assertion's last line, the text is
            # the author's, one run of the `.by` to the end of a line of it, but for where a name
            # is read from (see `_by_runner._by_span`): the `==`, the right side and what follows
            # it are the `.by`'s, with nothing the transpile leaves out between them, which would
            # make the right side another in the `.by`
            last = assertion.end_lineno
            after = by_span(left.end_lineno, last, left.end_col_offset, len(lines[last - 1]))
            if after is None or after[3] != len(by_lines[after[1] - 1]):
                return None
            by = by_span(*span)
            if by is None:
                return None
            # the right side is the literal its node is in the `.by` where the `.by` writes it as
            # the transpile does, which it does not where the transpile wrote a qualifier in front
            # of a name of it
            if _span_bytes(lines, *span) != _span_bytes(by_lines, *by):
                literal = None
            span, lines = by, by_lines
        line, end_line, start, end = span
        return _RightRange(
            path=path,
            line=line,
            end_line=end_line,
            start=_utf16_column(lines[line - 1], start),
            end=_utf16_column(lines[end_line - 1], end),
            literal=literal,
            repeated=repeated,
            in_test=in_test,
        )

    def _compile(self, path, config):
        """What the file at `path` holds now, as `_right_range` reads it: its assertions by where
        they are, its code objects by the name and first line python runs them with, as its python
        compiles them, with how one is moved to what python runs, and the lines the columns of its
        python count, the bytes of each, with, of a `.by` module, the `.by` place of a span of its
        python and the lines of the `.by`. `None` where it cannot be read so."""
        if _by_runner.is_transpile(path):
            return None
        signature = None
        if _by_runner.is_by_module(path):
            # which the runner reads again as `_Sources` reads a file of python
            transpile = _by_runner.held_transpile(path)
            if transpile is None:
                return None
            filename, python, by, moved, first_line, by_span = transpile
        else:
            signature = _by_runner.file_signature(path)
            known = self._compiled.get(path)
            if known is not None and known[0] == signature:
                return known[2]
            with _open(path, "rb") as handle:
                python = handle.read()
            # a file saved over while it was read is read again the next time
            if _by_runner.file_signature(path) != signature:
                return None
            filename, by, moved, first_line, by_span = path, None, None, None, None
        held = (filename, python, by)
        known = self._compiled.get(path)
        if known is not None and known[1] == held:
            compiled = known[2]
        else:
            compiled = self._compiled_from(config, held, moved, first_line, by_span)
        self._keep(path, signature, held, compiled)
        return compiled

    def _keep(self, path, signature, held, compiled):
        self._compiled.pop(path, None)
        while len(self._compiled) >= _SOURCES_KEPT:
            del self._compiled[next(iter(self._compiled))]
        self._compiled[path] = (signature, held, compiled)

    @staticmethod
    def _compiled_from(config, held, moved, first_line, by_span):
        filename, python, by = held
        # the map's columns count the lines of a `.by` split at each `\n` and their bytes from the
        # start of the file, where an editor also ends a line at a `\r` alone and counts no byte
        # order mark
        if by is not None and (by.startswith(_BOM) or b"\r" in by.replace(b"\r\n", b"")):
            return None
        with _catch_warnings():
            # what compiling it warns of was warned of as python imported it
            _simplefilter("ignore")
            generated = _rewritten_by(config, python, filename)
            tree = _parse(python, filename=filename)
        asserts = _asserts_of(tree)
        # each code object compiled by the name and first line it runs with, and how it is moved
        # to what runs, which is asked of the few that could be the one that failed
        codes = {}
        for each in _code_objects(generated):
            first = each.co_firstlineno if first_line is None else first_line(each)
            codes.setdefault((each.co_name, first), []).append(each)
        codes = (codes, (lambda code: code) if moved is None else moved)
        if by is None:
            # python's columns count the utf-8 of each line as python decodes the file
            lines = [line.encode("utf-8") for line in _decode_source(python).split("\n")]
            by_lines = None
        else:
            lines = python.split(b"\n")
            by_lines = [line.rstrip(b"\r\n") for line in by.split(b"\n")]
        return asserts, codes, [line.rstrip(b"\r\n") for line in lines], by_span, by_lines


def _asserts_of(tree):
    """The assertions of the module `tree`, each by where it is, `(line, end_line, start, end)`,
    with what it is in, as `_placed` reads it: `None` for the module, and otherwise `(<what>,
    <what that is in>)`, `<what>` being `_LOOPED` for the body of a `for`, `async for` or `while`
    loop, and the node of a function for its body."""
    found = {}
    pending = [(tree, None)]
    while pending:
        node, enclosing = pending.pop()
        if type(node) is _ASSERT:
            span = (node.lineno, node.end_lineno, node.col_offset, node.end_col_offset)
            found[span] = (node, enclosing)
        if type(node) in _FUNCTIONS:
            enclosing = (node, enclosing)
        body = {id(each) for each in node.body} if type(node) in _LOOPS else ()
        for child in _iter_child_nodes(node):
            pending.append((child, (_LOOPED, enclosing) if id(child) in body else enclosing))
    return found


# what `_asserts_of` says the body of a loop is
_LOOPED = object()


def _placed(enclosing, test):
    """Where an assertion in `enclosing`, as `_asserts_of` tells it, is, of the function of the
    test, whose code as the module compiles it is `test`, as `(repeated, in_test)`, each `None`
    where the code of the test is not known.

    `in_test` is whether it is in the function of the test: in its body, or in a function or a
    class defined in it, at any depth, rather than in another function of the module or in the
    module. `repeated` is whether it is in the body of a loop between it and the function of the
    test, or the module where it is in none. A function, a class or a lambda between them is
    counted in, as one defined in a loop runs each time the loop calls it, but the `else` of a
    loop is not, as it runs once."""
    if test is None:
        return None, None
    looped = False
    while enclosing is not None:
        what, enclosing = enclosing
        if what is _LOOPED:
            looped = True
        elif _defines(what, test):
            return looped, True
    return looped, False


def _defines(function, code):
    # whether the node of a function is the one python compiled to `code`, which it names as the
    # function is named, at the first line of its decorators or of the function where it has none
    first = min([function.lineno, *(each.lineno for each in function.decorator_list)])
    return function.name == code.co_name and first == code.co_firstlineno


def _same_code(code, other, compared=None):
    """Whether two code objects are equal as `==` of python 3.11 and later tells them, by their
    names, arguments, flags, first line, bytecode, constants, names of locals, line table and
    exception table, comparing each pair of code objects nested in their constants once, with
    `compared` what each pair compared so far came to. `==` compares a nested pair twice, once
    by its key among the constants and once as a constant, which doubles what it costs with each
    level of nesting. On older pythons, which have no exception table, it compares the line table
    they have."""
    if code is other:
        return True
    compared = {} if compared is None else compared
    pair = (id(code), id(other))
    known = compared.get(pair)
    if known is None:
        known = compared[pair] = (
            code.co_name == other.co_name
            and code.co_argcount == other.co_argcount
            and code.co_posonlyargcount == other.co_posonlyargcount
            and code.co_kwonlyargcount == other.co_kwonlyargcount
            and code.co_flags == other.co_flags
            and code.co_firstlineno == other.co_firstlineno
            # the bytecode as python runs it before it specializes it, each cache of an
            # instruction zeroed, which `==` leaves out
            and code.co_code == other.co_code
            and len(code.co_consts) == len(other.co_consts)
            and all(
                _same_constant(constant, theirs, compared)
                for constant, theirs in zip(code.co_consts, other.co_consts)
            )
            and code.co_names == other.co_names
            and code.co_varnames == other.co_varnames
            and code.co_cellvars == other.co_cellvars
            and code.co_freevars == other.co_freevars
            and getattr(code, _LINE_TABLE) == getattr(other, _LINE_TABLE)
            and (not _EXCEPTION_TABLED or code.co_exceptiontable == other.co_exceptiontable)
        )
    return known


def _same_constant(constant, other, compared):
    # whether two constants of code objects are equal as `==` of the code objects tells them:
    # by their keys (see `_constant_key`) and as themselves, each of a tuple of them compared
    # as a tuple's items are, the same object equal to itself
    if type(constant) is _CODE_TYPE or type(other) is _CODE_TYPE:
        return (
            type(constant) is _CODE_TYPE
            and type(other) is _CODE_TYPE
            and _same_code(constant, other, compared)
        )
    return (_constant_key(constant), constant) == (_constant_key(other), other)


def _constant_key(constant):
    """What python's `_PyCode_ConstantKey` compares a constant of a code object by, which tells
    apart what `==` alone does not: `1` from `1.0` and `True`, `0.0` from `-0.0`, and a tuple or
    a frozenset of them."""
    kind = type(constant)
    if constant is None or constant is Ellipsis or kind in (int, str, _CODE_TYPE):
        return constant
    if kind in (bool, bytes):
        return (kind, constant)
    if kind is float:
        if constant == 0.0 and _copysign(1.0, constant) < 0.0:
            return (kind, constant, None)
        return (kind, constant)
    if kind is complex:
        real = constant.real == 0.0 and _copysign(1.0, constant.real) < 0.0
        imaginary = constant.imag == 0.0 and _copysign(1.0, constant.imag) < 0.0
        if real and imaginary:
            return (kind, constant, True)
        if imaginary:
            return (kind, constant, False)
        if real:
            return (kind, constant, None)
        return (kind, constant)
    if kind is tuple:
        return (tuple(map(_constant_key, constant)), constant)
    if kind is frozenset:
        return (frozenset(map(_constant_key, constant)), constant)
    if kind is slice and _SLICE_KEYED:
        start, stop, step = constant.start, constant.stop, constant.step
        keys = slice(_constant_key(start), _constant_key(stop), _constant_key(step))
        return (keys, constant)
    return (id(constant), constant)


def _code_objects(code):
    # `code` and each code object it holds
    found = [code]
    for inner in code.co_consts:
        if type(inner) is _CODE_TYPE:
            found.extend(_code_objects(inner))
    return found


# what `_Generated` tells of the function of a frame, each a string, as a frame carries them
_GENERATED_KEYS = ("generated", "byName", "byBlockOf", "byFunction")


class _Generated:
    """What the function of a frame of a `.by` module stands for, where the transpiler wrote or
    renamed it, as the map's `FUNCTIONS` tells it (see `_by_runner.generated_functions`), each key
    of `_GENERATED_KEYS` it tells: `generated`, `"block"` for a block of the `.by`'s that the
    transpiler wraps in a function, `"renamed"` for a function of the `.by`'s that the transpiler
    writes again, under the name the `.by` gave it or another, `"helper"` for one of the
    transpiler's own, `byName`, the name a renamed function was written with, `byBlockOf`, the call
    or construct a block belongs to, and `byFunction`, the name of the nearest function around it
    whose name the `.by` wrote, each the `.by`'s text.

    The frame's code is matched to the function it was made from by compiling the transpile the run
    holds again, as the run compiled the module (see `_by_runner.compiled_with`), and finding the
    code object that compiles to it, by what `_same_code` compares of the two (see `_fingerprint`),
    which calls no code of the test's. The function is where its `def`, `async` or `lambda` is in
    the transpile: on python 3.11 and later where python says the code is made into a function, and
    on older pythons where the transpile has a function of the code's name at its first line, which
    of a lambda that shares its line with another is told only where every lambda of the line
    stands for the same.

    Nothing is told of a function whose name, or `lambda`, is the `.by`'s, nor where any of it
    cannot be told. A module is compiled again only once a frame of it is asked of, and once for
    the run, or once more for each time what the run holds of it changes: what its functions stand
    for is kept by the fingerprint of each one's code, and what it compiled to is not. It is never
    compiled where the transpiler wrote and renamed none of its functions."""

    def __init__(self):
        # what each module's functions were found to stand for, by its path: what the run held of
        # it and what compiled it as the run did when they were found, and how each function told
        # is told, by the fingerprint of its code
        self._modules = {}
        # the fingerprint of each code object of a frame asked of (see `_fingerprint`)
        self._fingerprints = {}
        # how many times each module was compiled to find what its functions stand for, by its
        # path, which a test of the reporter reads
        self.compiled = {}

    def told(self, code):
        """What the function of `code`, the code of a frame of a test, stands for, as
        `_GENERATED_KEYS` names it, `{}` where nothing is told."""
        try:
            return self._told(code)
        except _STOPPING:
            raise
        except BaseException:
            return {}

    def _told(self, code):
        path = code.co_filename
        if not _isabs(path) or not _by_runner.is_by_module(path):
            return {}
        functions = _by_runner.generated_functions(path)
        if not functions:
            return {}
        transpile = _by_runner.held_transpile(path)
        compile_source = _by_runner.compiled_with(path)
        if transpile is None or compile_source is None:
            return {}
        filename, python, by, moved, _, _ = transpile
        held = (filename, python, by, compile_source)
        known = self._modules.get(path)
        if known is None or known[0] != held:
            self.compiled[path] = self.compiled.get(path, 0) + 1
            try:
                found = _functions_told(compile_source, python, filename, by, moved, functions)
            except _STOPPING:
                raise
            except BaseException:
                found = {}
            known = self._modules[path] = (held, found)
        fingerprint = _fingerprint(code, self._fingerprints)
        told = None if fingerprint is None else known[1].get(fingerprint)
        return {} if told is None else dict(told)


def _functions_told(compile_source, python, filename, by, moved, functions):
    """How `_Generated` tells each function of the transpile `python` that `functions`, its
    module's `FUNCTIONS` unpacked, tells of, by the fingerprint of its code as `compile_source`
    compiles it and `moved` moves it to the `.by` `by`, as the module runs it. A fingerprint two of
    its code objects share is left out, as which of them a frame runs is not known."""
    with _catch_warnings():
        # what compiling it warns of was warned of as python imported it
        _simplefilter("ignore")
        module = compile_source(python, filename)
    places = _made_at(module) if _POSITIONED else _defined_at(python, filename)
    by_lines = by.split(b"\n")

    def text(place):
        line, start, end = place
        return by_lines[line][start:end].decode("utf-8")

    told, seen, shared, memo = {}, set(), set(), {}
    pending = [(module, moved(module))]
    while pending:
        code, moved_code = pending.pop()
        pending.extend(
            zip(
                [inner for inner in code.co_consts if type(inner) is _CODE_TYPE],
                [inner for inner in moved_code.co_consts if type(inner) is _CODE_TYPE],
            )
        )
        fingerprint = _fingerprint(moved_code, memo)
        if fingerprint is None:
            continue
        if fingerprint in seen:
            shared.add(fingerprint)
            continue
        seen.add(fingerprint)
        stands = {functions.get(at) for at in places(code)}
        if len(stands) != 1:
            continue
        stands = stands.pop()
        if stands is None:
            continue
        kind, place, around = stands
        description = [("generated", kind)]
        if place is not None:
            description.append(("byName" if kind == "renamed" else "byBlockOf", text(place)))
        if around is not None:
            description.append(("byFunction", text(around)))
        told[fingerprint] = tuple(description)
    for fingerprint in shared:
        told.pop(fingerprint, None)
    return told


def _made_at(module):
    """Where, on python 3.11 and later, each code object `module` holds is made into a function, as
    a function of a code object answering the zero-based line and column of the transpile at which
    its parent loads it, in a list, empty where it is loaded at none or at more than one. Each code
    object that holds another is disassembled once."""
    made = {}
    pending = [module]
    while pending:
        code = pending.pop()
        inner = [each for each in code.co_consts if type(each) is _CODE_TYPE]
        if not inner:
            continue
        pending.extend(inner)
        for instruction in _get_instructions(code):
            if instruction.opname == "LOAD_CONST" and type(instruction.argval) is _CODE_TYPE:
                positions = instruction.positions
                made.setdefault(id(instruction.argval), set()).add(
                    (positions.lineno, positions.col_offset)
                )

    def places(code):
        at = made.get(id(code), ())
        if len(at) != 1:
            return []
        line, column = next(iter(at))
        if line is None or column is None:
            return []
        return [(line - 1, column)]

    return places


def _defined_at(python, filename):
    """Where, on python 3.10 and older, which say no column of where a function is made, each
    function of the transpile `python` could be, as a function of a code object answering the
    zero-based lines and columns of the transpile of its `def`, by its name and first line, or of
    each lambda of the line of a lambda."""
    functions_at, lambdas_at = {}, {}
    for node in _walk(_parse(python, filename=filename)):
        if type(node) is _LAMBDA:
            lambdas_at.setdefault(node.lineno, []).append((node.lineno - 1, node.col_offset))
        elif type(node) in _FUNCTIONS:
            first = min([node.lineno, *(each.lineno for each in node.decorator_list)])
            functions_at[(node.name, first)] = (node.lineno - 1, node.col_offset)

    def places(code):
        if code.co_name == "<lambda>":
            return lambdas_at.get(code.co_firstlineno, [])
        at = functions_at.get((code.co_name, code.co_firstlineno))
        return [] if at is None else [at]

    return places


def _fingerprint(code, memo):
    """A digest of what `_same_code` compares of `code`, which two code objects it tells equal
    share, and `None` for one holding a constant no other is equal to as `_same_code` tells it: one
    whose key `_constant_key` takes from its identity, or a NaN, which is equal to nothing.
    `memo` holds what each code object asked of came to, by its id, with the code object, which
    keeps the id its own."""
    known = memo.get(id(code))
    if known is not None:
        return known[1]
    constants = []
    for constant in code.co_consts:
        part = _constant_part(constant, memo)
        if part is None:
            memo[id(code)] = (code, None)
            return None
        constants.append(part)
    compared = (
        code.co_name,
        code.co_argcount,
        code.co_posonlyargcount,
        code.co_kwonlyargcount,
        code.co_flags,
        code.co_firstlineno,
        code.co_code,
        tuple(constants),
        code.co_names,
        code.co_varnames,
        code.co_cellvars,
        code.co_freevars,
        getattr(code, _LINE_TABLE),
        code.co_exceptiontable if _EXCEPTION_TABLED else None,
    )
    digest = _sha256(repr(compared).encode("utf-8", "surrogatepass")).digest()
    memo[id(code)] = (code, digest)
    return digest


def _constant_part(constant, memo):
    # what `_fingerprint` holds of a constant of a code object, which tells it apart as
    # `_same_constant` does, `None` where no other is equal to it
    kind = type(constant)
    if kind is _CODE_TYPE:
        digest = _fingerprint(constant, memo)
        return None if digest is None else ("code", digest)
    if constant is None or constant is Ellipsis:
        return repr(constant)
    if kind in (str, bytes):
        return (kind.__name__, constant)
    if kind in (int, bool):
        return (kind.__name__, hex(constant))
    if kind is float:
        return None if constant != constant else ("float", constant.hex())
    if kind is complex:
        if constant != constant:
            return None
        return ("complex", constant.real.hex(), constant.imag.hex())
    if kind in (tuple, frozenset) or (kind is slice and _SLICE_KEYED):
        items = (
            (constant.start, constant.stop, constant.step) if kind is slice else tuple(constant)
        )
        parts = [_constant_part(each, memo) for each in items]
        if any(part is None for part in parts):
            return None
        if kind is frozenset:
            parts = sorted(map(repr, parts))
        return (kind.__name__, tuple(parts))
    return None


_GENERATED = _Generated()


def _utf16_column(line, column):
    # the column in utf-16 code units of the byte `column` of the utf-8 `line`
    return len(line[:column].decode("utf-8").encode("utf-16-le")) // 2


def _span_bytes(lines, line, end_line, start, end):
    # the bytes of `lines` from the byte `start` of the 1-based `line` to before the byte `end` of
    # `end_line`, each line ended by a `\n`
    if line == end_line:
        return lines[line - 1][start:end]
    inner = lines[line : end_line - 1]
    return b"\n".join([lines[line - 1][start:], *inner, lines[end_line - 1][:end]])


# what a literal is read with, bound as the plugin is loaded, as the test's patches are in place
# while it is read, and the text of one is parsed by `_compile_source`, never `ast.parse`. the
# types a value `_literal_text` writes is made of are these, each exactly, not a subclass, which
# can write and compare itself its own way: their `repr` calls no code of the test's, and neither
# does telling them by `is`, where `in` would ask a metaclass's `__eq__`. a frozenset is none of
# them, as `ast.literal_eval` reads no text of one
_repr, _type, _len, _zip = repr, type, len, zip
_literal_eval, _copysign = ast.literal_eval, math.copysign
_ONLY_AST, _CALL, _NAME = ast.PyCF_ONLY_AST, ast.Call, ast.Name
_INT, _FLOAT, _COMPLEX, _STR, _BYTES = int, float, complex, str, bytes
_BOOL, _NONE = bool, type(None)
_TUPLE, _LIST, _DICT, _SET = tuple, list, dict, set


def _literal_node(node):
    """Whether the node `node` is literal text: one holding no call or name, which
    `ast.literal_eval` takes, reading it calling no code of the test's. `False` where it holds one,
    as `set()` does, which `ast.literal_eval` takes whatever `set` names, and where
    `ast.literal_eval` refuses it, with the `ValueError` or `TypeError` it refuses one with, as
    `{[]}`, and `None` where reading it raised anything else but what `_STOPPING` names."""
    for each in _walk(node):
        if _type(each) is _CALL or _type(each) is _NAME:
            return False
    try:
        _literal_eval(node)
    except _STOPPING:
        raise
    except (ValueError, TypeError):
        return False
    except BaseException:
        return None
    return True


# how far `_literal_text` reads a value: how deeply its containers nest, how many values they
# hold in all, and how many characters its text has, past which it writes none
_LITERAL_DEPTH = 100
_LITERAL_VALUES = 10_000
_LITERAL_LENGTH = 100_000
# the most digits of an int `_literal_text` writes, as many as python writes of one by default,
# which a python before 3.11 writes in a time that grows as the square of them, and the bits of
# the largest int that has no more: one below a power of ten's, which no power of two is
_LITERAL_DIGITS = 4300
_LITERAL_INT_BITS = (10**_LITERAL_DIGITS).bit_length() - 1


def _literal_text(value):
    """The text of `value` as a python literal on one line, as `_actual_literal` reads it back, or
    `None`. It is told of a value made of `int`, `float`, `complex`, `str`, `bytes`, `bool` and
    `None` alone, and tuples, lists, dicts and sets of them, each of that very type, within the
    bounds of `_LITERAL_DEPTH`, `_LITERAL_VALUES`, `_LITERAL_DIGITS` and `_LITERAL_LENGTH`: its
    `repr`. It is `None` of any other, as of a list that holds itself and of a subclass of `int`,
    and where telling it raised anything but what `_STOPPING` names. Only the walk of the value and
    its `repr` are taken here, as pytest explains each comparison it fails, those a test catches
    too."""
    try:
        if not _literal_within_bounds(value):
            return None
        text = _repr(value)
        if _len(text) > _LITERAL_LENGTH or text.splitlines() != [text]:
            return None
        return text
    except _STOPPING:
        raise
    except BaseException:
        return None


def _actual_literal(value, text):
    """The text `_literal_text` wrote of `value` as pytest explained it, `text`, where
    `ast.literal_eval` reads it back as the very value it was written of, for an IDE to write the
    actual value of a failed `==` over its right side, and `None` otherwise, as of `nan`, of
    `(1-0j)`, which reads back as `1 - 0j`, whose imaginary part is `0.0`, of a value holding an
    empty set, whose text `set()` is a call, and where telling it raised anything but what
    `_STOPPING` names. It is told once, of the comparison reported, as `ast.literal_eval` takes
    time that `_literal_text` does not.

    The value read back is the one written where it is of the types `_literal_text` writes alone,
    and `repr` writes it as `text`: of those types `repr` writes no two values as one text, but
    the same set in two orders. A `float` is written as the shortest text `float` reads back as
    it, its sign with it, `-0.0` of the negative zero; a `complex` as its two parts are, each as a
    `float` but `1` of `1.0`, the real part left out only where it is the positive zero, which
    `complex` reads back part by part; a `nan` or an infinity as a name, which `ast.literal_eval`
    refuses, so that neither is in a value it reads back. An `int`, a `str` and a `bytes` is
    written as the literal of it, a `bool` and `None` as their names, and a container with the
    text of each item between delimiters, which the text of no item holds outside its quotes and
    brackets, and the text of each is the text of its own type alone: `True` not `1`, `1.0` not
    `1`, `(1+2j)` not `(1, 2j)`.

    A set read back can iterate in another order than the one written, and is then compared with
    `value` itself, type by type and item by item (see `_same_literal`), where `value` still
    writes as `text`, which a value a `finally` of the test changed since does not.

    The text is parsed by `compile` held from before the run, so a test that patches `ast.parse`
    or `compile` is told as one that does not, and parsing the `repr` of these types warns of
    nothing."""
    if text is None:
        return None
    try:
        tree = _compile_source(text, "<actual>", "eval", _ONLY_AST, dont_inherit=True)
        # `set()`, the text of an empty set, calls whatever `set` names where it is written
        for each in _walk(tree):
            if _type(each) is _CALL or _type(each) is _NAME:
                return None
        read = _literal_eval(tree)
        if not _literal_within_bounds(read):
            return None
        if _repr(read) == text:
            return text
        if _literal_text(value) == text and _same_literal(value, read):
            return text
        return None
    except _STOPPING:
        raise
    except BaseException:
        return None


def _same_literal(value, read):
    # whether `read`, what `ast.literal_eval` read back of the text of `value`, is `value`: of the
    # same types throughout, holding the same, which `==` does not tell alone, as `1 == 1.0 ==
    # True` and `0.0 == -0.0`
    pending = [(value, read)]
    while pending:
        written, back = pending.pop()
        kind = _type(written)
        if _type(back) is not kind:
            return False
        if kind is _FLOAT:
            if not _same_float(written, back):
                return False
        elif kind is _COMPLEX:
            if not (_same_float(written.real, back.real) and _same_float(written.imag, back.imag)):
                return False
        elif kind is _TUPLE or kind is _LIST:
            if _len(written) != _len(back):
                return False
            pending.extend(_zip(written, back))
        elif kind is _DICT:
            # `ast.literal_eval` makes a dict in the order its text writes it, that of `value`
            if _len(written) != _len(back):
                return False
            for (key, item), (back_key, back_item) in _zip(written.items(), back.items()):
                pending.append((key, back_key))
                pending.append((item, back_item))
        elif kind is _SET:
            # a set holds one of the values equal to each other, in any order
            if _len(written) != _len(back):
                return False
            held = {each: each for each in back}
            for each in written:
                if each not in held:
                    return False
                pending.append((each, held[each]))
        elif written != back:
            return False
    return True


def _same_float(written, back):
    # `nan` is equal to none, and `-0.0` is equal to `0.0`
    return written == back and _copysign(1.0, written) == _copysign(1.0, back)


def _literal_within_bounds(value):
    # whether `value` is made of the types `_literal_text` writes alone, within its bounds, read
    # without recursing: a container that holds itself is past them. each value is counted as the
    # container holding it is read, and the length of each as it is read, no more than the
    # characters its text has
    values, length = 1, 0
    pending = [(value, 1)]
    while pending:
        each, depth = pending.pop()
        kind = _type(each)
        if kind is _STR or kind is _BYTES:
            length += _len(each)
        elif kind is _INT:
            bits = each.bit_length()
            if bits > _LITERAL_INT_BITS:
                return False
            length += bits // 4
        elif kind is _FLOAT or kind is _COMPLEX or kind is _BOOL or kind is _NONE:
            length += 1
        elif kind is _TUPLE or kind is _LIST or kind is _SET or kind is _DICT:
            length += 2
            values += _len(each) * (2 if kind is _DICT else 1)
            if depth > _LITERAL_DEPTH or values > _LITERAL_VALUES:
                return False
            if kind is _DICT:
                for key, item in each.items():
                    pending.append((key, depth + 1))
                    pending.append((item, depth + 1))
            else:
                pending.extend((item, depth + 1) for item in each)
        else:
            return False
        if length > _LITERAL_LENGTH:
            return False
    return True


class _Reasons:
    """Puts on the report of a test that passed where `xfail(strict=True)` expected it to fail the
    reason it was expected to, which pytest writes into the failure it reports in its place, as
    `by_strict_xpass`, on the report of a phase pytest skipped, or that `xfail` expected to
    fail, what pytest was given of its reason where pytest wrote more, as `by_reason` (see
    `_given_reason`), and on the report of a phase pytest skipped where its skip was raised, as
    `_SKIP` (see `_skip_raised`)."""

    @pytest.hookimpl(wrapper=True, tryfirst=True)
    def pytest_runtest_makereport(self, item, call):
        # what pytest answers of each frame it asks whether `__tracebackhide__` hides, while it
        # makes the report of a phase that raised (see `_read_what_pytest_hides`)
        answers = None
        if call.excinfo is not None or _caught_by_unittest(item):
            answers = []
            _HIDING.append(answers)
        try:
            report = yield
        finally:
            if answers is not None:
                del _HIDING[_index_of(_HIDING, answers)]
        if report is None:
            return report
        # pytest's own `pytest_runtest_makereport` of `xfail`, where it fails such a test
        xfailed = item.stash.get(xfailed_key, None)
        if report.failed:
            if (
                xfailed is not None
                and xfailed.strict
                and call.when == "call"
                and call.excinfo is None
                and not item.config.option.runxfail
            ):
                # a report of a plugin's own need not take it
                with contextlib.suppress(AttributeError):
                    report.by_strict_xpass = xfailed.reason
        elif report.skipped or _xfailed(report):
            with _Untold():
                given = _given_reason(report, call, xfailed)
                if given is not None:
                    report.by_reason = given
            if not _xfailed(report):
                with _Untold():
                    raised = _skip_raised(item, call, report, answers or ())
                    # a report that holds the key already is a plugin's own
                    if raised is not None and _SKIP not in report.__dict__:
                        setattr(report, _SKIP, raised)
        return report


def _caught_by_unittest(item):
    # whether unittest caught what a phase of `item` raised, which pytest's unittest plugin hands
    # the phase only as its report is made, as it tells it
    return (
        _TEST_CASE_FUNCTION is not None
        and isinstance(item, _TEST_CASE_FUNCTION)
        and bool(getattr(item, "_excinfo", None))
    )


# pytest's item of a unittest test
_TEST_CASE_FUNCTION = getattr(_pytest.unittest, "TestCaseFunction", None)

# the key of a report `_Reasons` puts where its skip was raised under, which is no name of an
# attribute a plugin of its own can have, as `_UNSENDABLE` is not
_SKIP = "by:skip"

# what pytest's `pytest.skip()` and `pytest.xfail()` raise
_SKIPPED, _XFAILED = pytest.skip.Exception, pytest.xfail.Exception


def _given_reason(report, call, xfailed):
    """What the reason of a skipped phase, or of one `xfail` expected to fail, was given, where
    pytest wrote more than that: `[<what pytest wrote>, <what it was given>]`, and `None` where it
    wrote that alone. pytest writes a skip's reason after the name of the type of what
    `pytest.skip()` raised, as python writes an exception, `Skipped: `, and before what
    `pytest.xfail()` was given pytest 8.0 to 8.3 write `reason: `, and `[NOTRUN] ` before the
    reason of `xfail(run=False)`. Each is told by what the phase raised, and the text pytest wrote
    of it then: a reason a plugin writes over it is its own (see `_reason`)."""
    error = None if call.excinfo is None else call.excinfo.value
    message = getattr(error, "msg", None)
    if not isinstance(message, str):
        return None
    if _xfailed(report):
        written = report.wasxfail
        if not isinstance(error, _XFAILED) or written not in (message, "reason: " + message):
            return None
        reason = getattr(xfailed, "reason", None)
        if (
            xfailed is not None
            and not xfailed.run
            and isinstance(reason, str)
            and message == "[NOTRUN] " + reason
        ):
            return [written, reason]
        return None if written == message else [written, message]
    longrepr = report.longrepr
    if isinstance(error, _SKIPPED) and isinstance(longrepr, tuple) and len(longrepr) == 3:
        written = longrepr[2]
        name = _type_name(type(error))
        # python's text of the exception, which writes its notes after it
        if isinstance(written, str) and (
            written.startswith(f"{name}: {message}") if message else written == name
        ):
            return [written, written[len(name) + len(": ") :]]
    return None


def _reason(report):
    """The reason pytest holds of the report of a skipped phase, of one `xfail` expected to fail,
    or of a test that passed where it was expected to, and where pytest says a skip came from: the
    file as python names it and the 1-based line, `None` otherwise. The reason is pytest's text as
    the report holds it, but for what `_given_reason` tells it wrote of it, which is left out where
    the report still holds what pytest wrote, and `None` where it is empty or no `str`."""
    at = None
    if _xfailed(report):
        written = report.wasxfail
    elif getattr(report, "by_strict_xpass", None) is not None:
        written = report.by_strict_xpass
    elif report.skipped and isinstance(report.longrepr, tuple) and len(report.longrepr) == 3:
        path, line, written = report.longrepr
        at = (path, line)
    else:
        return None, None
    given = getattr(report, "by_reason", None)
    if isinstance(given, (list, tuple)) and len(given) == 2 and given[0] == written:
        written = given[1]
    return (_plain(written) if isinstance(written, str) and written else None), at


def _skip_raised(item, call, report, answers):
    """Where the skip of `report`, the report of a phase pytest skipped, was raised, `None` where
    the phase raised no `pytest.skip.Exception`, nor an exception group of nothing else.

    `raisedAt` is the frame the skip was raised from, as `_frame_of` tells it. It is the frame
    pytest says the exception was raised from, the deepest `__tracebackhide__` does not hide, as
    `answers` says pytest found it (see `_raised_from`). It is `None` where that cannot be told,
    and where the frame is pytest's own code, as of a `skip` or `skipif` mark.

    `function` is the name of the function whose place `skippedAt`, the place the report holds,
    is, and `None` where that is not told exactly. pytest puts a skip at the first line of the
    test's own function, as of a mark or a fixture, or at the frame it was raised from. That frame
    names a function where it is not the code of a module or of the body of a class, nor pytest's
    own code. Each names the function only where the report holds its place, and where both do,
    only where they name one.

    pytest puts an exception group of skips at the test's own function, or at the frame the group
    was raised from. Only the second is told, where the report holds that frame's place: the
    skip of a group has no one frame it was raised from otherwise."""
    excinfo = call.excinfo
    longrepr = report.longrepr
    if excinfo is None or not (isinstance(longrepr, tuple) and len(longrepr) == 3):
        return None
    error = excinfo.value
    if isinstance(error, _SKIPPED):
        group = False
    elif _of_skips(error):
        group = True
    else:
        return None
    path, line, _ = longrepr

    def holds(file, at):
        # whether the report holds the place of the 1-based line `at` of a file python names `file`
        return isinstance(path, str) and line == at and _abspath(path) == _abspath(file)

    framed = _Framed(item)
    test = framed.test
    entry = _raised_from(excinfo, answers)
    raised, named = None, set()
    if entry is not None:
        frame = _frame_of(entry, framed)
        placed = holds(frame["file"], frame["line"])
        if group and not placed:
            return None
        code = entry.frame.code.raw
        if not _pytest_s_own(code.co_filename):
            raised = frame
            if placed and code.co_flags & _CO_NEWLOCALS:
                named.add(entry.name)
    elif group:
        return None
    if not group and test is not None and holds(test.co_filename, test.co_firstlineno):
        named.add(test.co_name)
    return {"raisedAt": raised, "function": named.pop() if len(named) == 1 else None}


def _of_skips(error):
    """Whether `error` is an exception group of skips alone, at any depth, which pytest 9 reports
    as skipped. Its members are read as python holds them, and a group whose class gives them
    otherwise is none."""
    if not _is_group(error):
        return False
    members = _members(error)
    return bool(members) and all(
        isinstance(member, _SKIPPED) or _of_skips(member) for member in members
    )


def _raised_from(excinfo, answers):
    """The entry of the traceback of `excinfo` pytest says its exception was raised from, as
    pytest's `ExceptionInfo._getreprcrash` finds it: the deepest it was told `__tracebackhide__`
    does not hide, each deeper than it hidden. `answers` is what pytest was told of each entry it
    asked of while it made the report (see `_read_what_pytest_hides`). An entry it was told
    nothing of, or both of, leaves it untold, `None`: `__tracebackhide__` can be a callable, which
    is never asked again."""
    for entry in reversed(excinfo.traceback):
        told = {hidden for asked, of, hidden in answers if asked is entry and of is excinfo}
        if told != {True}:
            return entry if told == {False} else None
    return None


# the directory of pytest's own code, where it cuts a traceback, as python names it and with its
# links resolved
_PYTEST_OWN = tuple(
    {
        os.path.join(resolve(str(_pytest.nodes.tracebackcutdir)), "")
        for resolve in (os.path.abspath, os.path.realpath)
    }
)


def _pytest_s_own(path):
    # whether python's name of a file is of pytest's own code
    return _isabs(path) and any(
        found.startswith(_PYTEST_OWN) for found in (_abspath(path), _realpath(path))
    )


# what the reporter uses of the standard library, bound as the plugin is loaded: a test can patch
# what a module holds while it runs, as `monkeypatch.setattr(json, "dumps", ...)` does
_dumps = json.dumps
_abspath, _realpath, _isabs = os.path.abspath, os.path.realpath, os.path.isabs
_fspath = os.fspath
_python_version, _python_implementation = platform.python_version, platform.python_implementation
_join, _SEP = os.path.join, os.sep
_FROZEN = importlib.machinery.FrozenImporter
_getframe, _get_paths = sys._getframe, sysconfig.get_paths
_getsitepackages, _getusersitepackages = site.getsitepackages, site.getusersitepackages
_ENABLE_USER_SITE = site.ENABLE_USER_SITE
# the flag of the code of a function, which the code of a module or of the body of a class is not
_CO_NEWLOCALS = inspect.CO_NEWLOCALS

# pytest's formatter of a failure, which pytest 9 renamed
_FORMATTER = getattr(_pytest._code.code, "ExceptionInfoFormatter", None) or getattr(
    _pytest._code.code, "FormattedExcinfo"
)

# while a report is being made, what pytest's formatter writes into it (see `_Read`)
_RECORDING = []

# while the report of a phase that raised is being made, what pytest is told of each frame it asks
# whether `__tracebackhide__` hides (see `_read_what_pytest_hides`)
_HIDING = []
# what `__tracebackhide__` can be, the truth of which runs no code of a test's
_PLAIN_TRUTHS = (bool, int, type(None))


def _read_what_pytest_hides():
    """Has pytest say, while the report of a phase that raised is being made, what it is told of
    each frame of a traceback it asks whether `__tracebackhide__` hides, as it asks of the frames
    to find where the exception was raised from: `(entry, excinfo, hidden)`, `hidden` `None` where
    the answer is no plain truth. A callable `__tracebackhide__` is a test's own code, which is
    never asked again."""
    own = _pytest._code.code.TracebackEntry.ishidden
    if getattr(own, "_by_reads", False):
        return

    def ishidden(self, excinfo, *args, **kwargs):
        hidden = own(self, excinfo, *args, **kwargs)
        if _HIDING:
            told = bool(hidden) if type(hidden) in _PLAIN_TRUTHS else None
            _HIDING[-1].append((self, excinfo, told))
        return hidden

    ishidden._by_reads = True
    _pytest._code.code.TracebackEntry.ishidden = ishidden


def _index_of(items, item):
    # the place of `item` itself among `items`, which `list.index` tells by equality
    return next(at for at, each in enumerate(items) if each is item)


# what a report is given when what its `byTestReport` says of it could not be told: its test is
# sent none
_UNTOLD = ""


class _Read:
    """What pytest's formatter of a failure was seen writing into a report as it was made:
    `entries`, which frame each entry of a traceback it wrote is of, by the entry's id (see
    `_read_the_frames_pytest_reports`), and `texts`, what each text of an exception it had python
    write shows (see `_Shown`)."""

    def __init__(self):
        self.entries = {}
        self.texts = []


def _read_the_frames_pytest_reports():
    """Has pytest's formatter of a failure say, while a report is being made, which frame each
    entry of the traceback it writes into the report is of: pytest's filter of a test's frames,
    `--full-trace`, `--tb` and its cut of a recursion choose the frames, and only pytest's report
    of them says which it chose."""
    own = _FORMATTER.repr_traceback_entry
    if getattr(own, "_by_reads", False):
        return

    def repr_traceback_entry(self, entry, *args, **kwargs):
        __tracebackhide__ = True
        written = own(self, entry, *args, **kwargs)
        if _RECORDING and entry is not None:
            _RECORDING[-1].entries[id(written)] = (written, entry)
        return written

    repr_traceback_entry._by_reads = True
    _FORMATTER.repr_traceback_entry = repr_traceback_entry


# what python's text of an exception is read with, bound as the plugin is loaded
_TRACEBACK_EXCEPTION = traceback.TracebackException
# python's exception groups, which python before 3.11 has none of: a group there is the
# `exceptiongroup` package's, and its text is not read
_GROUP = getattr(builtins, "BaseExceptionGroup", None)
_GROUP_MEMBERS = None if _GROUP is None else vars(_GROUP)["exceptions"]
_NATIVE = _pytest._code.code.ReprTracebackNative
# what an exception was raised from, while handling and at, read as python holds them: the text
# python made of it read them as the exception's class gives them, and a class can give them by a
# property of its own, whose code is not called again
_SLOTS = ("__cause__", "__context__", "__traceback__")
_CAUSE, _CONTEXT, _TRACEBACK = (vars(BaseException)[name] for name in _SLOTS)
# the traceback of an exception whose class gives it one of its own, of which no frame is told
_LEFT_OUT = object()


def _own_slots(error):
    """Which of `_SLOTS` a class of `error` gives itself, before `BaseException`: python's text of
    it read those as the class gives them, which can be other than python holds them, and they
    are left out. Only the classes' own names are read, which runs none of their code."""
    own = set()
    for klass in type(error).__mro__:
        if klass is BaseException:
            break
        own.update(name for name in _SLOTS if name in vars(klass))
    return own


def _traceback_of(error):
    # the traceback python's text of `error` was made of, where it can be told
    if "__traceback__" in _own_slots(error):
        return _LEFT_OUT
    return _TRACEBACK.__get__(error)


def _is_group(error):
    return _GROUP is not None and isinstance(error, _GROUP)


# the exception whose text pytest is filtering, while it filters the text of each exception in it
_FILTERING = []


def _read_what_python_s_text_shows():
    """Has pytest's formatter of a failure say, while a report is being made, what python's text
    of an exception it writes into the report shows (see `_Shown`): pytest writes an exception
    group as python writes it, and an exception that has no traceback, and only that text says
    which frames, members and chained exceptions of it it shows.

    pytest 9.2 makes the text of a `TracebackException` of the group, which it filters of the
    frames it leaves out of a report, each exception in it in a call of its own. An older pytest,
    and pytest 9.2 for an exception that has no traceback, writes it with python's
    `format_exception`, which is called here as python defines it, of a `TracebackException` read
    as it writes, so that what it calls of the exception's own code it calls once. pytest 8.4 and
    later call the `format_exception` they import, and pytest 8.0 to 8.3 call it through python's
    `traceback` module, which they import: it is read there through a module standing for
    python's, in pytest's module alone, and python's own module is left as it is. A pytest that
    calls it neither way has none of its texts read."""
    code = _pytest._code.code
    held = vars(code)
    if "format_exception" in held:
        own_format = held["format_exception"]
        if not getattr(own_format, "_by_reads", False):
            code.format_exception = _reading_texts(own_format)
    elif held.get("traceback") is traceback:
        code.traceback = _TracebackReading(traceback, _reading_texts(traceback.format_exception))
    own_filter = getattr(code, "_filter_tracebackexception", None)
    if own_filter is not None and not getattr(own_filter, "_by_reads", False):

        def _filter_tracebackexception(tb_exc, e, tbfilter):
            __tracebackhide__ = True
            if not _RECORDING or _FILTERING:
                return own_filter(tb_exc, e, tbfilter)
            shown = None
            # the frames of the text are matched to the traceback before the filter leaves any
            # out, which it leaves out of each exception in it
            with _Untold():
                shown = _Shown(tb_exc, e, _traceback_of(e), True)
            _FILTERING.append(e)
            try:
                filtered = own_filter(tb_exc, e, tbfilter)
            finally:
                _FILTERING.pop()
            if shown is not None:
                with _Untold():
                    shown.watch()
                    _RECORDING[-1].texts.append(shown)
            return filtered

        _filter_tracebackexception._by_reads = True
        code._filter_tracebackexception = _filter_tracebackexception


class _TracebackReading(types.ModuleType):
    """python's `traceback` module as pytest 8.0 to 8.3 read it, by the name they import it as:
    `format_exception` is `format_exception`, and each other name is the module's own."""

    def __init__(self, module, format_exception):
        super().__init__(module.__name__, module.__doc__)
        self._by_module = module
        self.format_exception = format_exception

    def __getattr__(self, name):
        return getattr(self._by_module, name)


def _reading_texts(own_format):
    """pytest's `format_exception`, `own_format`, saying what python's text of an exception it
    writes into a report shows (see `_read_what_python_s_text_shows`)."""

    def format_exception(*args, **kwargs):
        __tracebackhide__ = True
        # pytest calls it with the exception's type, the exception and the traceback to start
        # at, and `chain=False` where it writes the chain itself
        if not (
            _RECORDING
            and len(args) == 3
            and set(kwargs) <= {"chain"}
            and isinstance(args[1], BaseException)
            and args[0] is type(args[1])
        ):
            return own_format(*args, **kwargs)
        _, value, tb = args
        chain = kwargs.get("chain", True)
        text = _TRACEBACK_EXCEPTION(type(value), value, tb, compact=True)
        with _Untold():
            shown = _Shown(text, value, tb, chain)
            shown.watch()
            _RECORDING[-1].texts.append(shown)
        return list(text.format(chain=chain))

    format_exception._by_reads = True
    return format_exception


class _CannotTell(Exception):
    """Raised where what python's text of an exception shows cannot be told exactly."""


class _Shown:
    """What python's text of an exception, made of the `TracebackException` `text` of the
    exception `error`, starting at the traceback `tb`, and written with its chain where `chain`,
    shows of each exception in it: the frames of each, the members of a group, and the exceptions
    chained to each, each as the text writes it.

    The `TracebackException` of an exception holds one of each exception chained to it, by
    `__cause__` and `__context__`, and of a group one of each of its `exceptions`, and of its
    traceback one frame of each entry: each is matched to what it was made of as it was made.
    What the text writes is read as it writes it: its lines, which exceptions it writes the line
    of, what that line says, and which frames it writes of each, as it cuts a recursion."""

    def __init__(self, text, error, tb, chain):
        self.chain = chain
        self.error = error
        self.root = text
        # the lines of the text, once it is written
        self.lines = None
        # what is known of each exception of the text, by the id of its `TracebackException`
        self.nodes = {}
        queue = [(text, error, tb)]
        while queue:
            text, error, tb = queue.pop()
            if id(text) in self.nodes:
                continue
            left_out = tb is _LEFT_OUT
            entries = []
            while tb is not None and not left_out:
                entries.append(tb)
                tb = tb.tb_next
            frames = list(text.stack)
            # the text has a frame of each entry, unless `sys.tracebacklimit` cut it
            aligned = len(frames) == len(entries) and all(
                summary.filename == entry.tb_frame.f_code.co_filename
                and summary.lineno == entry.tb_lineno
                for summary, entry in zip(frames, entries)
            )
            self.nodes[id(text)] = {
                "text": text,
                "error": error,
                # the entry of each frame, by the frame's id
                "entries": (
                    {id(summary): (summary, entry) for summary, entry in zip(frames, entries)}
                    if aligned
                    else None
                ),
                # what the text wrote of the exception's line, and the frames it wrote of it
                "line": None,
                "frames": None,
                # whether each member is matched to the member of the group it was made of
                "members": False,
                # whether its frames are left out, its class giving it its own traceback
                "left_out": left_out,
            }
            own = _own_slots(error)
            # an exception chained by a link the class gives itself is left out, with what is
            # chained to it
            for name, chained, slot in (
                ("__cause__", text.__cause__, _CAUSE),
                ("__context__", text.__context__, _CONTEXT),
            ):
                if chained is not None and name not in own:
                    of = slot.__get__(error)
                    if of is None:
                        raise _CannotTell
                    queue.append((chained, of, _traceback_of(of)))
            members = None if text.exceptions is None else _members(error)
            if members is not None and len(members) == len(text.exceptions):
                self.nodes[id(text)]["members"] = True
                queue.extend(
                    (member, of, _traceback_of(of)) for member, of in zip(text.exceptions, members)
                )

    def watch(self):
        """Has the text say, as it is written, what it writes of each exception in it."""
        for node in self.nodes.values():
            _watch(node)
        own_format = self.root.format

        def format(*args, **kwargs):
            lines = []
            for line in own_format(*args, **kwargs):
                lines.append(line)
                yield line
            self.lines = lines

        self.root.format = format

    def wrote(self, written):
        """Whether the text is the one whose lines are `written`, each line the one it wrote."""
        lines = self.lines
        return (
            lines is not None
            and len(lines) == len(written)
            and all(line is each for line, each in zip(lines, written))
        )

    def node_of(self, error):
        """The node of the exception `error` where the text writes it as chained to its first,
        or that first itself, `None` where it does not."""
        node = self.nodes[id(self.root)]
        for chained, _ in [(node, None), *self.chained(node)]:
            if chained["error"] is error:
                return chained
        return None

    def chained(self, node):
        """The exceptions the text writes chained to the one of `node`, outward first, each with
        its relation to the exception before it, as python chains them."""
        chained = []
        if not self.chain:
            return chained
        text = node["text"]
        while True:
            if text.__cause__ is not None:
                text, relation = text.__cause__, "cause"
            elif text.__context__ is not None and not text.__suppress_context__:
                text, relation = text.__context__, "context"
            else:
                return chained
            # one left out, as its link is the class's own, ends the chain
            if id(text) not in self.nodes:
                return chained
            chained.append((self.nodes[id(text)], relation))

    def frames(self, node, framed):
        """The frames the text writes of the exception of `node`, deepest last."""
        text = node["text"]
        if node["line"] is None:
            raise _CannotTell
        if not text.stack or node["left_out"]:
            return []
        if node["frames"] is None or node["entries"] is None:
            raise _CannotTell
        frames = []
        for summary in node["frames"]:
            known = node["entries"].get(id(summary))
            if known is None or known[0] is not summary:
                raise _CannotTell
            frames.append(_native_frame(known[1], framed))
        return frames

    def members(self, node, framed):
        """The members the text writes of the group of `node`, each as `exception_of` tells it,
        and how many it leaves out, as python leaves out those past its `max_group_width`."""
        text = node["text"]
        if not node["members"]:
            raise _CannotTell
        written = []
        for member in text.exceptions:
            of = self.nodes[id(member)]
            if of["line"] is None:
                break
            written.append(self.exception_of(of, framed))
        # python writes the first of the members alone, and a group nested deeper than its
        # `max_group_depth` as a line of its own, which is told of none
        if len(written) != min(len(text.exceptions), text.max_group_width):
            raise _CannotTell
        return {"members": written, "omittedMembers": len(text.exceptions) - len(written)}

    def described(self, node, framed, relation=None, outermost=False):
        """The exception of `node` as the text writes it: its type, what its line says after the
        name of its type, its frames and, of a group, its members. The members of a group that is
        no member itself, `outermost`, are left out where any of them cannot be told, and a member
        whose members cannot be told cannot be told itself."""
        error_type = type(node["error"])
        if node["line"] is None:
            raise _CannotTell
        described = {
            "type": _type_name(error_type),
            "message": _message(node["line"].rstrip(), error_type),
            "frames": self.frames(node, framed),
        }
        if relation is not None:
            described["relation"] = relation
        if node["text"].exceptions is not None:
            if outermost:
                described.update(_members_of(self, node, framed))
            else:
                described.update(self.members(node, framed))
        return described

    def exception_of(self, node, framed):
        """A member, as `described`, with the exceptions the text writes chained to it as
        `causes`, the innermost first."""
        exception = self.described(node, framed)
        exception["causes"] = [
            self.described(chained, framed, relation)
            for chained, relation in reversed(self.chained(node))
        ]
        return exception


def _members_of(shown, node, framed):
    """The members `shown` tells of the group of `node`, and none where it cannot tell them, as of a
    group python writes deeper than its `max_group_depth` in, and one whose class overrides its
    `exceptions`."""
    try:
        return shown.members(node, framed)
    except _CannotTell:
        return {}


def _members(group):
    """The members of the exception group `group`, as python's `TracebackException` read them,
    `None` for a group whose class overrides `exceptions`, which does not tell them."""
    for klass in type(group).__mro__:
        if "exceptions" in vars(klass):
            if vars(klass)["exceptions"] is not _GROUP_MEMBERS:
                return None
            return _GROUP_MEMBERS.__get__(group)
    return None


def _watch(node):
    """Has the `TracebackException` of `node` say, as its text is written, what it writes of its
    exception's line and of its frames, each a call of a method of its own: the line of an
    exception the text leaves out is never written, and a frame of a recursion it cuts is
    written and then left out."""
    text = node["text"]
    own_line = text.format_exception_only

    def format_exception_only(*args, **kwargs):
        lines = []
        for line in own_line(*args, **kwargs):
            lines.append(line)
            yield line
        # the line of a group alone, as the text writes it, and not with its members' lines
        if not args and not kwargs.get("show_group", False):
            node["line"] = "".join(lines)

    text.format_exception_only = format_exception_only
    stack = text.stack
    own_summary, own_stack = stack.format_frame_summary, stack.format
    # each frame's text, by the text's id, while the frames are written
    summaries = {}

    def format_frame_summary(summary, *args, **kwargs):
        line = own_summary(summary, *args, **kwargs)
        if line is not None:
            summaries[id(line)] = (line, summary)
        return line

    def format(*args, **kwargs):
        lines = own_stack(*args, **kwargs)
        node["frames"] = [
            summaries[id(line)][1]
            for line in lines
            if id(line) in summaries and summaries[id(line)][0] is line
        ]
        summaries.clear()
        return lines

    stack.format_frame_summary, stack.format = format_frame_summary, format


def _native_frame(entry, framed):
    # a frame python's text writes, of the traceback entry `entry`, as `_frames` tells one, of
    # which the text writes no arguments or locals
    code = entry.tb_frame.f_code
    frame = {
        "file": code.co_filename,
        "line": entry.tb_lineno,
        "function": code.co_name,
        "test": framed.test is not None and code is framed.test,
        "args": {},
        "locals": {},
    }
    if entry.tb_frame.f_globals.get("__loader__") is _FROZEN:
        frame["frozen"] = True
    frame.update(_GENERATED.told(code))
    return frame


class _Details:
    """Puts on the report of each phase of a test what the test's `byTestReport` says of the phase
    beyond its standard messages, where the test ran: as `by_details`, the exception a phase failed
    with, the exceptions chained to it, and the frames of each pytest's report of it holds, read
    off that report, with the members of a group as python's text of it in the report writes
    them; and as `by_log`, the records pytest's logging captured in a phase. Each is
    plain data, which a pytest-xdist worker sends as it is. A file is named as python names it,
    and the pytest that writes the messages names it as the project does once the test has
    finished: a test can patch what that takes while it runs. The explanation of an exception is
    without the lines pytest's cut of the explanation of a comparison added, and then `truncated`,
    where `comparisons` tells them (see `_Comparisons.untruncated`).

    No `__repr__`, `__str__` or comparison of the test's values is called that pytest did not call
    reporting the test, but that of the values a failed test is parametrized with, which pytest
    writes as it reports the failure. A passing phase that logged nothing has neither, and what
    could not be told leaves `by_details` `_UNTOLD`."""

    def __init__(self, config, comparisons):
        self._config = config
        self._comparisons = comparisons

    @pytest.hookimpl(wrapper=True, tryfirst=True)
    def pytest_runtest_makereport(self, item, call):
        __tracebackhide__ = True
        read = _Read()
        _RECORDING.append(read)
        try:
            report = yield
        finally:
            _RECORDING.remove(read)
        if report is None:
            return report
        try:
            log = self._log()
            details = None
            if call.excinfo is not None and (report.failed or _xfailed(report)):
                details = _failure(item, call.excinfo, report, read)
                # an explanation whose cut cannot be told is sent as pytest wrote it
                with _Untold():
                    exception = details["exception"]
                    explanation = exception["explanation"]
                    kept = self._comparisons.untruncated(call.excinfo.value, explanation)
                    if kept is not None:
                        exception["explanation"], exception["truncated"] = kept, True
        except _STOPPING:
            raise
        except BaseException:
            log, details = None, _UNTOLD
        # a report of a plugin's own need not take them
        with _Untold():
            if log:
                report.by_log = log
            if details is not None:
                report.by_details = details
        return report

    @pytest.hookimpl(tryfirst=True)
    def pytest_runtest_logreport(self, report):
        # a subtest's report is made of its test's while the test runs, holding the records its
        # test has logged so far, which are not the subtest's
        if _is_subtest(report):
            with _Untold():
                getattr(report, "__dict__", {}).pop("by_log", None)

    def _log(self):
        # the records of the phase, of which pytest's log of it is written, in one pass
        logging = self._config.pluginmanager.get_plugin("logging-plugin")
        if logging is None:
            return None
        return [_log_record(record) for record in logging.report_handler.records]


def _failure(item, excinfo, report, read):
    """The exception of `excinfo` that failed the phase `report` is of, the exceptions chained to
    it, each with what pytest's crash line of it says, and the frames of each the report holds,
    by the entries of the report `read` says the frames of."""
    value = excinfo.value
    # pytest's chain of the exception: the cause it was raised from, or else the exception it was
    # raised while handling, each once, and none it was raised `from None` while handling
    chain = [(value, None)]
    seen = {id(value)}
    error = value
    while True:
        if error.__cause__ is not None:
            error, relation = error.__cause__, "cause"
        elif error.__context__ is not None and not error.__suppress_context__:
            error, relation = error.__context__, "context"
        else:
            break
        if id(error) in seen:
            break
        seen.add(id(error))
        chain.append((error, relation))
    # pytest's report of each, the innermost first. it writes one report of the exception alone
    # where it shows no chain: of a fixture it could not find, under `--tb=native`, and of an item
    # of a plugin's own that writes its failure itself
    written = getattr(report.longrepr, "chain", None)
    framed = _Framed(item)
    # the exceptions python's text of a group writes chained to it, where pytest's chain stops at
    # the group, as pytest 9.2's does, the innermost first
    inside = []
    if written is not None and len(written) != len(chain):
        groups = [at for at, (error, _) in enumerate(chain) if _is_group(error)]
        found = None
        if groups and len(written) == groups[0] + 1:
            found = _text_of(read, written[0][0], chain[groups[0]][0])
        if found is None:
            written = None
        else:
            chain = chain[: len(written)]
            shown, node = found
            inside = [
                shown.described(chained, framed, relation, outermost=True)
                for chained, relation in reversed(shown.chained(node))
            ]
    if written is None:
        crash = getattr(report.longrepr, "reprcrash", None)
        written = [None] * (len(chain) - 1) + [(None, crash, None)]
    shown = [*inside]
    # each exception's relation is how it led to the exception after it, outward
    for (error, relation), each in zip(reversed(chain), written):
        reprtraceback, reprcrash = (None, None) if each is None else each[:2]
        text = getattr(reprcrash, "message", None)
        exception = {
            "type": _type_name(type(error)),
            "message": None if text is None else _message(text, type(error)),
            "explanation": [] if text is None else text.split("\n"),
            "relation": relation,
            "frames": _frames(reprtraceback, read, framed),
        }
        # pytest writes a group as python writes it
        found = _text_of(read, reprtraceback, error) if _is_group(error) else None
        if found is not None:
            of, node = found
            exception["frames"] = of.frames(node, framed)
            exception.update(_members_of(of, node, framed))
        shown.append(exception)
    *causes, outermost = shown
    exception = {key: said for key, said in outermost.items() if key not in ("relation", "frames")}
    for cause in causes:
        cause.pop("explanation", None)
    details = {"exception": exception, "causes": causes, "frames": outermost["frames"]}
    callspec = getattr(item, "callspec", None)
    if report.failed and callspec is not None:
        # pytest writes the values of a failed test's parameters as it reports it
        details["paramReprs"] = {
            _plain(name): saferepr(value) for name, value in callspec.params.items()
        }
    return details


def _text_of(read, reprtraceback, error):
    """The text of an exception python wrote that pytest wrote as `reprtraceback`, its report of
    the exception `error` or of one it is chained to, and the node of `error` in it, `None` where
    it is no text this reporter read, as pytest writes python's text into the report: an older
    pytest's of a group chained to another is of the other and its chain."""
    entries = getattr(reprtraceback, "reprentries", None)
    if not isinstance(reprtraceback, _NATIVE) or not entries or len(entries) != 1:
        return None
    written = getattr(entries[0], "lines", None)
    if written is None:
        return None
    for shown in read.texts:
        if shown.wrote(written):
            node = shown.node_of(error)
            return None if node is None else (shown, node)
    return None


def _message(text, error_type):
    # what pytest's crash line of an exception says after the name of its type, which it leaves
    # out of an assertion it rewrote
    name = _type_name(error_type)
    if text.startswith(name + ": "):
        return text[len(name) + 2 :]
    return "" if text == name else text


def _frames(reprtraceback, read, framed):
    """The frames of the entries of `reprtraceback`, pytest's report of the traceback of one
    exception, deepest last: those `read` says it wrote of a frame, but one written as the
    exception's value alone, as `pytest.fail(pytrace=False)` asks. Each has its file as python
    names it, `frozen` for code python holds rather than reads, and the arguments and locals
    pytest wrote of it."""
    frames = []
    for written in getattr(reprtraceback, "reprentries", ()):
        known = read.entries.get(id(written))
        if known is None or known[0] is not written or written.style == "value":
            continue
        entry = known[1]
        args = getattr(written, "reprfuncargs", None)
        local = getattr(written, "reprlocals", None)
        frames.append(
            {
                **_frame_of(entry, framed),
                "args": {} if args is None else {name: shown for name, shown in args.args},
                "locals": {} if local is None else _locals(local.lines),
            }
        )
    return frames


def _frame_of(entry, framed):
    """Where the traceback entry `entry` of pytest's is, in a test `framed` tells of: its file as
    python names it, its 1-based line and its function, whether it is the frame of the test's own
    function, `frozen` for code python holds rather than reads, and what its function stands for
    where the transpiler wrote or renamed it (see `_Generated`)."""
    code = entry.frame.code.raw
    frame = {
        "file": code.co_filename,
        "line": entry.lineno + 1,
        "function": entry.name,
        "test": framed.test is not None and code is framed.test,
    }
    if entry.frame.f_globals.get("__loader__") is _FROZEN:
        frame["frozen"] = True
    frame.update(_GENERATED.told(code))
    return frame


class _Framed:
    """The test whose frames are told: the code of its own function, whose frame is the test's,
    `None` where it is not known"""

    __slots__ = ("test",)

    def __init__(self, item):
        self.test = _test_code(item)


def _locals(lines):
    # the locals pytest wrote of a frame, each a line of its name, padded, ` = ` and its value
    shown = {}
    for line in lines:
        name, equals, value = line.partition(" = ")
        if equals:
            shown[name.rstrip()] = value
    return shown


def _test_code(item):
    # the code of the test's own function, whose frame is the test's, as pytest finds it to cut
    # its report of a failure at
    if not isinstance(item, pytest.Function):
        return None
    try:
        return getrawcode(get_real_func(item.obj))
    except _STOPPING:
        raise
    except BaseException:
        return None


def _log_record(record):
    # a record pytest's logging captured, the message of which it wrote as it captured it, as its
    # level, logger, message, file as python names it, and line
    message = record.__dict__.get("message")
    if not isinstance(message, str):
        try:
            message = record.getMessage()
        except _STOPPING:
            raise
        except BaseException:
            message = saferepr(record.msg)
    return (record.levelname, record.name, message, record.pathname, record.lineno)


def _type_name(error_type):
    # the name python writes an exception's type by
    module = error_type.__module__
    if module in ("builtins", "__main__"):
        return error_type.__qualname__
    return f"{module}.{error_type.__qualname__}"


class _Described:
    """Puts on each report a pytest-xdist worker sends what the pytest that started it says of
    the test, which is known there by its node id alone."""

    def __init__(self, names):
        self._names = names
        self._nodeid = pytest.StashKey()
        self._test = pytest.StashKey()
        # the tests in each suite, until one of them is run
        self._tests = {}

    def pytest_itemcollected(self, item):
        # pytest-xdist writes the test's group on it
        item.stash[self._nodeid] = item.nodeid

    @pytest.hookimpl(trylast=True)
    def pytest_collection_finish(self, session):
        for item in session.items:
            suites = _suites(item)
            outside = _outside(suites)
            for suite in suites:
                tests = self._tests.setdefault(_suite_id(suite, outside), [])
                tests.append(outside + item.nodeid)

    def _of(self, item):
        known = item.stash.get(self._test, None)
        if known is None:
            test = self._names.of_item(item, item.stash.get(self._nodeid, None))
            # a suite's tests are sent once, with the first of them this worker runs
            tests = {
                suite: self._tests.pop(suite)
                for suite, _, _ in test["suites"]
                if suite in self._tests
            }
            item.stash[self._test] = known = (test, tests)
        return known

    @pytest.hookimpl(wrapper=True, tryfirst=True)
    def pytest_runtest_protocol(self, item, nextitem):
        # before its fixtures, which can patch what it takes to say where it is
        self._of(item)
        return (yield)

    @pytest.hookimpl(wrapper=True, tryfirst=True)
    def pytest_runtest_makereport(self, item, call):
        report = yield
        # a report is sent as its attributes
        if report is not None:
            report.by_test, report.by_tests = self._of(item)
        return report

    @pytest.hookimpl(wrapper=True)
    def pytest_report_to_serializable(self, config, report):
        # pytest's explanation of a comparison writes each side's text as it is, half a surrogate
        # pair among it, and a pytest-xdist worker cannot send that: it is sent with backslashes
        # in its place, as what reads the report as it is sent reads it, and as it was beside it,
        # which the pytest that started the worker reads back
        unsendable = []
        data = _sendable((yield), None, unsendable)
        # a report that has an attribute of that name, which `setattr` alone can give it, is sent
        # with backslashes alone
        if unsendable and isinstance(data, dict) and _UNSENDABLE not in data:
            data[_UNSENDABLE] = unsendable
        return data


# the key of a report a pytest-xdist worker sends under which are the strings it could not send as
# they were, as `_sendable` puts them: no attribute a report is given by its name is called so
_UNSENDABLE = "by:unsendable"


def _sendable(value, at, unsendable):
    """`value`, of a report as a pytest-xdist worker sends it, with every string utf-8 cannot encode
    written with backslashes where it cannot. `at` is where `value` is in the report, `None` for the
    report and otherwise `(<where its container is>, <step>)`, and each string written so is put in
    `unsendable` as `[<steps>, <its utf-8 read as latin-1>]`, a lone surrogate as python's
    `surrogatepass` encodes it, which `_sent_back` reads back. A step is `[0, <index or key>]` into
    an item of a list or a tuple or into the value of a key, and `[1, <key as sent>]` into a key."""
    if isinstance(value, str):
        try:
            value.encode("utf-8")
        except UnicodeEncodeError:
            original = value.encode("utf-8", "surrogatepass").decode("latin-1")
            unsendable.append([_steps(at), original])
            return value.encode("utf-8", "backslashreplace").decode()
        return value
    if isinstance(value, dict):
        sent = {}
        for key, item in value.items():
            in_key = []
            key_sent = _sendable(key, None, in_key)
            unsendable.extend(
                [[*_steps(at), [1, key_sent], *steps], original] for steps, original in in_key
            )
            sent[key_sent] = _sendable(item, (at, [0, key_sent]), unsendable)
        return sent
    if isinstance(value, list):
        return [_sendable(item, (at, [0, index]), unsendable) for index, item in enumerate(value)]
    if isinstance(value, tuple):
        return tuple(
            _sendable(item, (at, [0, index]), unsendable) for index, item in enumerate(value)
        )
    return value


def _steps(at):
    # the steps to where `at` is, as `_sendable` writes them
    steps = []
    while at is not None:
        at, step = at
        steps.append(step)
    return steps[::-1]


def _sent_back(value, unsendable):
    """`value`, a report a pytest-xdist worker sent, with each string `_sendable` wrote with
    backslashes as it was, `unsendable` saying which, or `None` where `unsendable` is not what
    `_sendable` writes of `value`: a list of `[<steps>, <original>]`, as `_sendable` writes them,
    each at a place of its own, which holds the original, a string utf-8 cannot encode, written
    with backslashes."""
    if type(unsendable) is not list:
        return None
    changes = {}
    for entry in unsendable:
        if type(entry) is not list or len(entry) != 2:
            return None
        steps, original = entry
        if type(steps) is not list or not steps or type(original) is not str:
            return None
        try:
            original = original.encode("latin-1").decode("utf-8", "surrogatepass")
        except UnicodeError:
            return None
        if _encodes(original):
            return None
        node = changes
        for at, step in enumerate(steps):
            if type(step) is not list or len(step) != 2 or step[0] not in (0, 1):
                return None
            if type(step[0]) is not int or type(node) is not dict:
                return None
            try:
                step = (step[0], step[1])
                if at < len(steps) - 1:
                    node = node.setdefault(step, {})
                elif step in node:
                    return None
                else:
                    node[step] = original
            except TypeError:
                # a key no dict can have
                return None
    put_back = []
    try:
        value = _changed_back(value, changes, put_back)
    except ValueError:
        return None
    return value if len(put_back) == len(unsendable) else None


def _encodes(text):
    # whether utf-8 can encode `text`
    try:
        text.encode("utf-8")
    except UnicodeEncodeError:
        return False
    return True


def _changed_back(value, changes, put_back):
    # `value` with what `changes` says of it and what it holds read back, each string put back in
    # `put_back`, and a `ValueError` where a place does not hold what `_sendable` wrote there
    if changes is None:
        return value
    if isinstance(changes, str):
        if type(value) is not str or value != changes.encode("utf-8", "backslashreplace").decode():
            raise ValueError(value)
        put_back.append(changes)
        return changes
    if type(value) is dict:
        return {
            _changed_back(key, changes.get((1, key)), put_back): _changed_back(
                item, changes.get((0, key)), put_back
            )
            for key, item in value.items()
        }
    if type(value) is list or type(value) is tuple:
        items = [
            _changed_back(item, changes.get((0, index)), put_back)
            for index, item in enumerate(value)
        ]
        return items if type(value) is list else tuple(items)
    raise ValueError(value)


class _TeamCity:
    """Reports the run as the TeamCity service messages an IDE's test runner reads.

    Each test file is a suite named by the project file, relative to the project, and
    each class collected in it a suite inside it, so the tree is the project's. A test
    carries its pytest node id as `metainfo`, which is how it is run again. Each message
    of a test or a suite says which by its `nodeId`, and one that starts it what it is in
    by its `parentNodeId`, so that tests run at once by pytest-xdist are told apart. Every
    `locationHint` is `file://` and an absolute path, with `:` and a 1-based line
    for a class or a test, of the project file.

    A failing `==` is reported with what each side was, `actual` the left and
    `expected` the right, as PyCharm reports python's.

    A test's own output is sent with it: what it wrote, each other section pytest captured of it,
    under its title, and the warnings it raised. pytest's terminal report is left with what is of
    no test: its header, the warnings of none, and the counts.
    """

    def __init__(self, config, names, comparisons):
        self._config = config
        self._names = names
        self._comparisons = comparisons
        self._capture = config.pluginmanager.getplugin("capturemanager")
        self._process = os.getpid()
        # the suites started and not finished, in the order they were, by their own ids
        self._open = {}
        # the tests left to run in each suite, how often each is to run, by its own id. `None`
        # for a suite that was finished and opened again
        self._left = {}
        # how often each test has finished, by its own id
        self._done = collections.Counter()
        # how often pytest-xdist's workers run each test between them, and how many times that
        # is still to be counted
        self._times = 1
        self._uncounted = 0
        # the test whose protocol this process is running
        self._held = None
        # the test running in each pytest-xdist worker, by the worker's id, and each a plugin
        # reports from elsewhere, by its node id
        self._running = {}
        # the workers that died with a test that had ended, which pytest-xdist says next whether
        # they died in
        self._down = set()
        # the tests that were running in a worker that died and are to run again, by node id
        self._again = {}
        # the tests the run stopped in
        self._stopped = []
        # where each test starting in a worker is, by its node id
        self._starting = {}
        self._ids = _by_teamcity.Ids()
        # what the run is asked to be reported by, while it runs
        self._taken = None
        # the warnings sent with a test, by its node id and pytest's text of each
        self._warned = collections.Counter()
        # pytest's logging plugin, when its live log of the test this process runs is sent with
        # the test, and the phase it is logging
        self._logging = None
        self._live_when = None
        self._live_shown = False
        # how many records of the live log were sent
        self._live_sent = 0
        # which files are of no project, once a test is reported
        self._library = None

    def _message(self, kind, **attributes):
        # a plugin that runs tests in processes forked from this one reports them here
        if os.getpid() != self._process:
            return
        text = _by_teamcity.message(kind, **attributes)
        # pytest captures the program's output while a test runs, and a message is
        # never written while it does: it would land in the test's output
        if self._capture is None:
            self._write(text)
        else:
            with self._capture.global_and_fixture_disabled():
                self._write(text)

    def _write(self, text):
        # a message is a line of its own, and pytest's terminal can have left one open, as
        # `--setup-show` does
        if self._config.pluginmanager.get_plugin("terminalreporter") is not None:
            terminal = self._config.get_terminal_writer()
            if terminal.width_of_current_line:
                terminal.line()
                terminal.flush()
        try:
            sys.stdout.write(_by_teamcity.written(text, sys.stdout))
        except UnicodeEncodeError:
            # a stream that encodes as it does not say it does
            sys.stdout.write(text.encode("ascii", "by_teamcity").decode("ascii"))
        sys.stdout.flush()

    @pytest.hookimpl(wrapper=True)
    def pytest_report_from_serializable(self, config, data):
        # a report of a pytest-xdist worker holds each string as the test made it, as it would
        # without workers
        if isinstance(data, dict) and _UNSENDABLE in data:
            sent = {key: value for key, value in data.items() if key != _UNSENDABLE}
            try:
                sent_back = _sent_back(sent, data[_UNSENDABLE])
            except _STOPPING:
                raise
            except BaseException:
                sent_back = None
            # what is not the record `_sendable` writes is left as it was sent, the key among it
            if isinstance(sent_back, dict):
                data.clear()
                data.update(sent_back)
        return (yield)

    def pytest_sessionstart(self, session):
        self._taken = _by_teamcity.taken()
        plugins = self._config.pluginmanager
        terminal = plugins.get_plugin("terminalreporter")
        if terminal is not None:
            _leave_the_tests(terminal, self._warned)
            plugins.register(_NoTestLines(), "_by_no_test_lines")
        logging = plugins.get_plugin("logging-plugin")
        if isinstance(getattr(logging, "log_cli_handler", None), _LiveLoggingStreamHandler):
            self._send_the_live_log(logging)
        self._message("enteredTheMatrix")
        # a session none can be told of is sent none
        with _Untold():
            self._message("bySession", data=_session(self._config))

    @pytest.hookimpl(wrapper=True)
    def pytest_fixture_setup(self, fixturedef):
        options = yield
        endpoint = os.environ.get(_PLAYWRIGHT_ENDPOINT)
        if endpoint and fixturedef.argname == "connect_options":
            given = options.values() if isinstance(options, dict) else ()
            if any(isinstance(value, str) and value == endpoint for value in given):
                self._message("byPlaywright", connect="endpoint")
            else:
                where = _by_teamcity.function_location(fixturedef.func)
                self._message(
                    "byPlaywright",
                    connect="project",
                    **({} if where is None else {"locationHint": where}),
                )
        return options

    def pytest_unconfigure(self, config):
        _by_teamcity.put_back(self._taken)

    def _send_the_live_log(self, logging):
        # pytest's live log writes each record as it is logged, while the test runs: of a test this
        # process runs, it is sent with the test as it is logged, under pytest's title of each
        # phase it logs in
        self._logging = logging
        handler = logging.log_cli_handler
        set_when, emit = handler.set_when, handler.emit

        def logging_in(when):
            set_when(when)
            self._live_when, self._live_shown = when, False

        def write(record):
            test = self._held
            if test is None:
                return emit(record)
            try:
                text = handler.format(record) + handler.terminator
            except Exception:
                handler.handleError(record)
                return None
            if self._live_when and not self._live_shown:
                self._live_shown = True
                text = f"----- live log {self._live_when} -----\n" + text
            test["live"][id(record)] = record
            self._live_sent += 1
            self._message(
                "testStdErr", **test["names"], out=text, **_section_of("live log", self._live_when)
            )
            return None

        handler.set_when, handler.emit = logging_in, write
        self._config.pluginmanager.register(_LivePhases(self), "_by_live_phases")

    @pytest.hookimpl(wrapper=True, tryfirst=True)
    def pytest_runtest_makereport(self, item, call):
        report = yield
        # whether every record pytest captured of the phase was sent as the live log, by the
        # report of the phase, which the test keeps
        test = self._held
        if self._logging is not None and test is not None and test["item"] is item:
            captured = self._logging.report_handler.records
            sent = all(id(record) in test["live"] for record in captured)
            test["logged"][id(report)] = sent
        return report

    def pytest_warning_recorded(self, warning_message, when, nodeid, location):
        # a warning raised in no test, or in a test that cannot be told from another running under
        # its node id, is left to pytest's report
        if when != "runtest" or not nodeid:
            return
        running = [*self._running.values()]
        if self._held is not None:
            running.append(self._held)
        of = [test for test in running if test["nodeid"] == nodeid]
        if len(of) == 1:
            of[0]["warnings"].append(warning_record_to_str(warning_message))
            of[0]["warning_records"].append(warning_message)

    @pytest.hookimpl(optionalhook=True)
    def pytest_configure_node(self, node):
        # a pytest-xdist worker is of this run, and its environment does not say so
        node.workerinput[_REPORTED] = True

    def pytest_collectreport(self, report):
        # a file or directory that failed to collect, or skipped as a whole, is a test
        # of its own: there is no other node to put it on
        if not (report.failed or report.skipped):
            return
        path = os.path.join(self._config.rootpath, report.fspath)
        name = _by_teamcity.file_name(path)
        node = self._ids.of(report.nodeid or name)
        self._message(
            "testStarted",
            name=name,
            nodeId=node,
            parentNodeId=_ROOT,
            locationHint=_by_teamcity.location(path),
        )
        if report.failed:
            # pytest counts a file that failed to collect as an error
            self._message(
                "testFailed",
                name=name,
                nodeId=node,
                message=_crash(report),
                details=str(report.longrepr),
                **_ERROR,
            )
        else:
            self._message("testIgnored", name=name, nodeId=node, message=_skip_reason(report))
        self._message("testFinished", name=name, nodeId=node)

    @pytest.hookimpl(trylast=True)
    def pytest_collection_finish(self, session):
        for item in session.items:
            suites = _suites(item)
            outside = _outside(suites)
            for suite in suites:
                left = self._left.setdefault(_suite_id(suite, outside), collections.Counter())
                left[outside + item.nodeid] += 1
        self._message("testCount", count=str(len(session.items)))

    @pytest.hookimpl(optionalhook=True)
    def pytest_xdist_setupnodes(self, config, specs):
        # each worker collects every test, and they are run once, unless each worker was
        # asked to run them all
        self._times = len(specs) if config.getoption("dist") == "each" else 1
        self._uncounted = self._times
        # workers none can be told of are sent none
        with _Untold():
            self._message("byWorkers", data=_workers(config, specs))

    @pytest.hookimpl(optionalhook=True)
    def pytest_xdist_node_collection_finished(self, node, ids):
        # a worker that replaces one that died collects what it runs the rest of
        if self._uncounted:
            self._uncounted -= 1
            self._message("testCount", count=str(len(ids)))

    @pytest.hookimpl(wrapper=True, tryfirst=True)
    def pytest_runtest_protocol(self, item, nextitem):
        # what is reported in here is of the test, by whatever node id, and a plugin can run it
        # more than once in here, or another test
        outer = self._held
        if outer is not None and outer["item"] is item:
            return (yield)
        running = self._start(item.nodeid, self._names.of_item(item))
        running["item"] = item
        self._held = running
        try:
            result = yield
        except BaseException:
            self._stopped.append(running)
            raise
        else:
            self._finish(running)
            return result
        finally:
            if self._held is running:
                self._held = outer

    def _start(self, nodeid, test, index=None):
        parent = None
        for suite, name, location in test["suites"]:
            if suite not in self._open:
                self._open_suite(suite, name, location, parent)
            parent = suite
        if parent is not None:
            self._open[parent]["inside"] += 1
        names = {"name": test["name"], "nodeId": self._ids.of(test["id"])}
        self._message(
            "testStarted",
            **names,
            parentNodeId=self._node_of(parent),
            locationHint=test["location"],
            metainfo=test["nodeid"],
            # with pytest capturing it, a test's output is sent with its result
            captureStandardOutput="false" if self._captures() else "true",
        )
        return {
            "nodeid": nodeid,
            "index": index,
            "id": test["id"],
            "names": names,
            "location": test["location"],
            "suites": [suite for suite, _, _ in test["suites"]],
            "phases": [],
            "params": test.get("params"),
            "warnings": [],
            "warning_records": [],
            "subtests": 0,
            # the records of its live log sent with it, by their ids, and whether the captured
            # records of each phase were all among them, by the id of the phase's report
            "live": {},
            "logged": {},
            "item": None,
            # whether pytest said it has finished, and whether its worker died in it
            "said": False,
            "died": False,
        }

    def _open_suite(self, suite, name, location, parent):
        names = {"name": name, "nodeId": self._ids.of(suite)}
        self._message(
            "testSuiteStarted",
            **names,
            parentNodeId=self._node_of(parent),
            locationHint=location,
        )
        if parent is not None:
            self._open[parent]["inside"] += 1
        # how many of the suites and tests in it are not finished
        self._open[suite] = {"names": names, "parent": parent, "inside": 0}

    def _close_suite(self, suite):
        opened = self._open[suite]
        if opened["inside"]:
            return
        del self._open[suite]
        # opened again, for a test that runs again, it is left open for what else does
        self._left[suite] = None
        self._message("testSuiteFinished", **opened["names"])
        if opened["parent"] is not None:
            self._open[opened["parent"]]["inside"] -= 1

    def _node_of(self, suite):
        return _ROOT if suite is None else self._open[suite]["names"]["nodeId"]

    def _captures(self):
        return self._capture is not None and self._config.getoption("capture") != "no"

    def pytest_runtest_logstart(self, nodeid, location):
        self._starting[nodeid] = location
        self._settle()

    def pytest_runtest_logfinish(self, nodeid, location):
        of = [key for key, running in self._running.items() if running["nodeid"] == nodeid]
        if len(of) == 1:
            self._running[of[0]]["said"] = True
            if of[0] == (nodeid,):
                self._end(of[0])

    @pytest.hookimpl(optionalhook=True)
    def pytest_testnodedown(self, node, error):
        self._settle()
        worker = node.gateway.id
        running = self._running.get(worker)
        if running is None:
            return
        if error is not None:
            # pytest-xdist reports the test of most workers that die, next
            if _ended(running):
                self._down.add(worker)
            else:
                running["died"] = True
        elif _ended(running):
            self._end(worker)

    def _settle(self, worker=None):
        for down in self._down - {worker}:
            self._down.discard(down)
            self._end(down)

    def pytest_runtest_logreport(self, report):
        # the report of a test its process died running has a phase of its own
        died = report.when == "???"
        if not died and report.when not in ("setup", "call", "teardown"):
            return
        worker = _worker(report)
        if worker is None and self._held is not None:
            self._held["phases"].append(report)
            return
        self._settle(worker)
        self._down.discard(worker)
        for suite, tests in getattr(report, "by_tests", {}).items():
            if suite not in self._left:
                self._left[suite] = collections.Counter(tests * self._times)
                self._left[suite].subtract({test: self._done[test] for test in tests})
                self._left[suite] += collections.Counter()
        key = worker if worker is not None else (report.nodeid,)
        running = self._running.get(key)
        if running is None or not _is_of(running, report):
            # a test is over when its worker runs another: a plugin that runs one again says it
            # has finished each time
            self._end(key)
            index = getattr(report, "item_index", None)
            again = self._again.get(report.nodeid)
            if again:
                running = again.pop()
                running["index"] = index
            else:
                test = getattr(report, "by_test", None)
                if test is None:
                    location = self._starting.get(report.nodeid, report.location)
                    test = self._names.of_report(report, location)
                running = self._start(report.nodeid, test, index)
            self._running[key] = running
        running["phases"].append(report)
        running["said"] = False
        if died:
            running["died"] = False
            del self._running[key]
            if report.outcome in ("passed", "failed", "skipped"):
                self._finish(running)
            else:
                # a plugin has it run again, in the worker that replaces the one that died
                self._again.setdefault(report.nodeid, []).append(running)

    def _end(self, key):
        running = self._running.pop(key, None)
        if running is not None:
            self._finish(running)

    def _finish(self, test):
        names, phases = test["names"], test["phases"]
        own = []
        failed_subtests = []
        for report in phases:
            previous = own[-1] if own else None
            if _is_subtest(report):
                if report.failed:
                    failed_subtests.append(report)
                self._subtest(test, report, previous)
            else:
                own.append(report)
                logged = test["logged"].get(id(report), False)
                self._output(names, report, previous, logged)
        if test["warnings"]:
            warnings = _section("warnings", "".join(test["warnings"]))
            self._message("testStdErr", **names, out=warnings, **_section_of("warnings"))
            # what was sent with the test is left out of pytest's warnings summary
            for text in test["warnings"]:
                self._warned[test["nodeid"], text] += 1
        failed = [report for report in own if report.failed]
        skipped = [report for report in own if report.skipped]
        finished = {}
        # the report the test came to what it did by, and what it came to and in which phase where
        # no report says
        decided, outcome, phase = None, None, None
        # the teardown that failed after the phase that decided it
        teardown = None
        if failed:
            self._failed(names, failed, test["item"])
            decided = failed[0]
            teardown = _teardown_after(own, decided)
        elif test["died"]:
            self._message("testFailed", **names, message="the worker running it died", details="")
            outcome = "failed"
        elif skipped:
            self._ignored(names, skipped[0])
            decided = skipped[0]
        elif not own:
            self._message("testIgnored", **names, message="nothing was reported of it")
            outcome = "skipped"
        elif failed_subtests:
            # a test a subtest of which failed has failed, as pytest 9 fails it, whichever
            # subtests ran: pytest-subtests and pytest's own `unittest` subtests pass it
            count = len(failed_subtests)
            s = "s" if count > 1 else ""
            message = f"contains {count} failed subtest{s}"
            self._message("testFailed", **names, message=message)
            outcome, phase = "failed", failed_subtests[0].when
        else:
            xpassed = [report for report in own if _xfailed(report)]
            if xpassed:
                finished = _xpassed(xpassed[-1])
            last = _ran_last(own)
            calls = [report for report in last if report.when == "call"]
            decided = (xpassed or calls or last)[-1]
        if decided is not None:
            outcome, phase = _outcome(decided), decided.when
        duration = sum(report.duration for report in own)
        self._report(
            names,
            {
                "outcome": outcome,
                "phase": phase,
                "duration": duration,
                "params": test["params"],
                # each report of the test holds the properties the ones before it held
                "properties": own[-1].user_properties if own else (),
            },
            decided,
            test["item"],
            {"log": _ran_last(own), "warnings": test["warning_records"]},
            teardown,
        )
        self._message("testFinished", **names, duration=str(int(duration * 1000)), **finished)
        for report in phases:
            # pytest keeps each report to the end of the run
            for said in (
                "by_comparison",
                "by_compared",
                "by_details",
                "by_log",
                "by_reason",
                _SKIP,
                "by_strict_xpass",
                "by_test",
                "by_tests",
            ):
                getattr(report, "__dict__", {}).pop(said, None)
        self._starting.pop(test["nodeid"], None)
        self._done[test["id"]] += 1
        if test["suites"]:
            self._open[test["suites"][-1]]["inside"] -= 1
        for suite in reversed(test["suites"]):
            left = self._left.get(suite)
            if left is None:
                continue
            left[test["id"]] -= 1
            if left[test["id"]] <= 0:
                del left[test["id"]]
            if not left:
                self._close_suite(suite)

    def _output(self, names, report, previous, logged):
        # what was captured of a test, each section once: a report holds every section the
        # reports of the test before it held, `previous` the last of them, which a plugin that runs
        # the test again keeps too. pytest's log of a phase the live log sent every record of is
        # not sent again
        before = collections.Counter(map(tuple, previous.sections if previous else ()))
        for title, content in map(tuple, report.sections):
            if before[title, content] > 0:
                before[title, content] -= 1
                continue
            if not content or (logged and title.startswith("Captured log")):
                continue
            if "stdout" in title:
                self._message("testStdOut", **names, out=content)
            elif "stderr" in title:
                self._message("testStdErr", **names, out=content)
            else:
                self._message(
                    "testStdErr", **names, out=_section(title, content), **_captured(title)
                )

    def _report(self, names, result, decided, item, sections, teardown=None):
        """Sends the `byTestReport` of a test: what it came to, `result`, the exception of the
        report `decided` it, the exception of the report of its `teardown` that failed after
        that, and the log records and warnings of it, `sections`, each file named as the project
        names it. A test none can be told of is sent none: the reporter never breaks a run."""
        try:
            data = self._data(result, decided, item, sections, teardown)
        except _STOPPING:
            raise
        except BaseException:
            data = None
        if data is not None:
            self._message("byTestReport", **names, data=data)

    def _data(self, result, decided, item, sections, teardown):
        details = getattr(decided, "by_details", None)
        if details == _UNTOLD:
            return None
        details = details or {}
        # what the teardown raised, which is left out where it could not be told
        torn = getattr(teardown, "by_details", None) or None
        if self._library is None:
            self._library = _Library()
        frame, located = self._library.frame, self._library.located
        exception = details.get("exception")
        if exception is not None:
            # the sides of the `==` the standard message carries, as pytest's full diff wrote
            # them where it wrote them, and where the right side is written
            standard = self._comparisons.of(decided, item)
            if standard is not None:
                left, right = self._comparisons.of(decided, item, "by_compared") or standard
                comparison = {"op": "==", "left": left, "right": right}
                actual = self._comparisons.of(decided, item, "by_actual_literal")
                if actual is not None:
                    comparison["actualLiteral"] = actual
                written = self._comparisons.of(decided, item, "by_right_range")
                if written is not None:
                    written = _RightRange._make(written)
                    comparison["rightRange"] = {
                        "file": located(written.path, written.line)["file"],
                        "line": written.line,
                        "endLine": written.end_line,
                        "start": written.start,
                        "end": written.end,
                    }
                    for key, told in (
                        ("literal", written.literal),
                        ("repeated", written.repeated),
                        ("inTest", written.in_test),
                    ):
                        if told is not None:
                            comparison["rightRange"][key] = told
                exception = {**exception, "comparison": comparison}
            exception = _with_frames(exception, frame)
        data = {
            "outcome": result["outcome"],
            "phase": result["phase"],
            "durationMs": int(result["duration"] * 1000),
            "params": result["params"],
        }
        if result.get("properties"):
            with _Untold():
                data["properties"] = [
                    {"name": str(name), "value": str(value)}
                    for name, value in result["properties"]
                ]
        if "subtest" in result:
            # what the subtest was given, which is left out where its heading cannot be read
            with _Untold():
                data["subtest"] = _given(*result["subtest"])
        if "paramReprs" in details:
            data["paramReprs"] = details["paramReprs"]
        reason, at = (None, None) if decided is None else _reason(decided)
        if reason is not None:
            data["reason"] = reason
        if at is not None:
            # where pytest says a skip came from, which a plugin's own skip can say otherwise, with
            # the function that is, and the frame the skip was raised from
            function, raised = _skip_of(decided)
            with _Untold():
                skipped_at = located(*at)
                if function is not None:
                    skipped_at = {**skipped_at, "function": function}
                data["skippedAt"] = skipped_at
            if raised is not None:
                with _Untold():
                    data["skipRaisedAt"] = self._library.place(raised)
        data.update(
            {
                "exception": exception,
                "causes": [_with_frames(cause, frame) for cause in details.get("causes", ())],
                "frames": [frame(each) for each in details.get("frames", ())],
            }
        )
        if torn is not None:
            data["teardown"] = _with_frames(
                {**torn["exception"], "frames": torn["frames"], "causes": torn["causes"]}, frame
            )
        data.update(
            {
                "sections": {
                    "log": [
                        {
                            "level": level,
                            "logger": logger,
                            "message": message,
                            **located(path, line),
                        }
                        for report in sections["log"]
                        for level, logger, message, path, line in getattr(report, "by_log", ())
                    ],
                    "warnings": [
                        {
                            "category": warning.category.__name__,
                            "message": str(warning.message),
                            **located(warning.filename, warning.lineno),
                        }
                        for warning in sections["warnings"]
                    ],
                },
            }
        )
        return _dumps(data, ensure_ascii=False, separators=(",", ":"))

    def _failed(self, names, failed, item):
        # one failure is sent of a test, the first of its phases that failed, with what the others
        # raised after it under pytest's own heading of each
        first = failed[0]
        comparison = self._comparisons.of(first, item)
        message = _crash(first)
        compared = {}
        if comparison is not None:
            actual, expected = comparison
            compared = {"type": "comparisonFailure", "expected": expected, "actual": actual}
        outcome = {}
        strict = getattr(first, "by_strict_xpass", None)
        if strict is not None:
            message = f"XPASS(strict) {strict}" if strict else "XPASS(strict)"
            outcome = _XPASSED
        elif first.when in _ERRING:
            message = f"error at {first.when}: {message}"
            outcome = _ERROR
        # a report that says no more than the message is left out: pytest's of a strict xpass, and
        # pytest 9's of a test a subtest of which failed, which is its message
        written = str(first.longrepr)
        details = [] if strict is not None or written == message else [written]
        for report in failed[1:]:
            if report.when in _ERRING:
                details.append(f"_____ ERROR at {report.when} of {_head_line(report)} _____")
            details.append(str(report.longrepr))
        self._message(
            "testFailed",
            **names,
            message=message,
            details="\n\n".join(details) if details else None,
            **compared,
            **outcome,
        )

    def _ignored(self, names, report):
        outcome = {"outcome": "xfailed"} if _xfailed(report) else {}
        self._message("testIgnored", **names, message=_skip_reason(report), **outcome)

    def _subtest(self, test, report, previous):
        # a subtest is a test of its own, in its test, which is where it is
        test["subtests"] += 1
        parent = test["names"]["nodeId"]
        heading = _subtest_name(report)
        names = {
            "name": _plain(heading),
            "nodeId": self._ids.of(f"{parent}[sub]{test['subtests']}"),
        }
        self._message(
            "testStarted",
            **names,
            parentNodeId=parent,
            locationHint=test["location"],
            subtest="true",
        )
        self._output(names, report, previous, False)
        if report.failed:
            self._failed(names, [report], None)
        elif report.skipped:
            self._ignored(names, report)
        finished = _xpassed(report) if report.passed and _xfailed(report) else {}
        # the records pytest logged in a subtest are known as the text of its log alone
        self._report(
            names,
            {
                "outcome": _outcome(report),
                "phase": report.when,
                "duration": report.duration,
                "params": test["params"],
                "subtest": (report, heading),
            },
            report,
            None,
            {"log": [], "warnings": []},
        )
        self._message(
            "testFinished", **names, duration=str(int(report.duration * 1000)), **finished
        )

    @pytest.hookimpl(trylast=True)
    def pytest_sessionfinish(self, session):
        again = [running for tests in self._again.values() for running in tests]
        for running in again:
            running["died"] = True
        left = [*self._stopped, *self._running.values(), *again]
        self._stopped, self._running, self._again = [], {}, {}
        # a test the run stopped in is left running, and so are the suites it is in
        for running in left:
            failed = any(report.failed for report in running["phases"])
            if running["died"] or failed or _ended(running):
                self._finish(running)
        for suite in reversed(list(self._open)):
            self._close_suite(suite)


def _skip_of(report):
    """What `_skip_raised` put on `report` of where its skip was raised, the `function` of
    `skippedAt` and the frame it was raised from, each `None` where it is not told or is not what
    `_skip_raised` puts there, as a worker sends it."""
    told = getattr(report, "__dict__", {}).get(_SKIP)
    if type(told) is not dict:
        return None, None
    function, raised = told.get("function"), told.get("raisedAt")
    if type(function) is not str:
        function = None
    kinds = {"file": str, "line": int, "function": str, "test": bool}
    if not (
        type(raised) is dict
        and all(type(raised.get(key)) is kind for key, kind in kinds.items())
        and raised.keys() <= {*kinds, "frozen", *_GENERATED_KEYS}
        and raised.get("frozen", True) is True
        and all(type(raised[key]) is str for key in _GENERATED_KEYS if key in raised)
        and raised.get("generated", "helper") in ("block", "renamed", "helper")
    ):
        raised = None
    return function, raised


def _session(config):
    """The json of the `bySession` of the run of `config`: what pytest's header of a session writes,
    read where pytest reads it. The python, its version and implementation as `platform` names them
    and its executable, pytest's version, each plugin of a distribution, as the header's `plugins`
    lists them, its name and version, the `rootdir` and `configfile` pytest found, the arguments
    pytest was given, and whether pytest-xdist runs the tests in workers, which it does with its
    `dsession` plugin registered."""
    plugins = []
    for _, distribution in config.pluginmanager.list_plugin_distinfo():
        plugin = {
            "name": _plain(distribution.project_name),
            "version": _plain(distribution.version),
        }
        # a distribution can register more than one plugin, and the header names it once
        if plugin not in plugins:
            plugins.append(plugin)
    inipath = config.inipath
    data = {
        "python": {
            "version": _python_version(),
            "implementation": _python_implementation(),
            "executable": sys.executable,
        },
        "pytest": {"version": pytest.__version__},
        "plugins": plugins,
        "rootdir": _fspath(config.rootpath),
        "configfile": None if inipath is None else _fspath(inipath),
        "args": [_plain(_fspath(argument)) for argument in config.invocation_params.args],
        "xdist": config.pluginmanager.has_plugin("dsession"),
    }
    return _dumps(data, ensure_ascii=False, separators=(",", ":"))


def _workers(config, specs):
    """The json of the `byWorkers` of a run pytest-xdist starts the workers of `specs` for: how
    many it starts, as its header's `created:` counts them, and how many `-n` asked for, as
    pytest-xdist holds it once it has turned `auto` and `logical` into a number, which a run of
    `--tx` alone has none of."""
    data = {"workers": len(specs)}
    asked = getattr(config.option, "numprocesses", None)
    if type(asked) is int:
        data["asked"] = asked
    return _dumps(data, ensure_ascii=False, separators=(",", ":"))


# the phases a failure of is an error of the test, as pytest counts it, and the attributes an
# error, and a test that passed where it was expected to fail, are sent with
_ERRING = ("setup", "teardown")
_ERROR = {"error": "true", "outcome": "error"}
_XPASSED = {"outcome": "xpassed"}


def _teardown_after(reports, decided):
    # the report of the teardown that failed after the phase of the report `decided` failed, in
    # the same run of the test, each run starting with its setup
    after = False
    for report in reports:
        if report is decided:
            after = True
        elif after and report.when == "setup":
            return None
        elif after and report.when == "teardown" and report.failed:
            return report
    return None


def _with_frames(exception, frame):
    # an exception `_Details` sent, with its frames, and those of each of its members and of each
    # exception chained to a member, as `_Library.frame` tells them
    told = {**exception}
    if "frames" in told:
        told["frames"] = [frame(each) for each in told["frames"]]
    for inside in ("members", "causes"):
        if inside in told:
            told[inside] = [_with_frames(each, frame) for each in told[inside]]
    return told


def _xfailed(report):
    # pytest's own mark of a report of a test that was expected to fail
    return hasattr(report, "wasxfail")


def _xpassed(report):
    # the attributes of the `testFinished` of a test that passed where `xfail` expected it to
    # fail: the outcome, and the reason it was expected to
    return {**_XPASSED, "message": _plain(report.wasxfail)}


def _outcome(report):
    # what a test came to by the report that decided it, as its standard messages say it
    if report.failed:
        if getattr(report, "by_strict_xpass", None) is not None:
            return "xpassed"
        return "error" if report.when in _ERRING else "failed"
    if report.skipped:
        return "xfailed" if _xfailed(report) else "skipped"
    return "xpassed" if _xfailed(report) else "passed"


def _ran_last(reports):
    # the reports of the last time a test ran, of one a plugin ran again: each time starts with
    # its setup
    setups = [index for index, report in enumerate(reports) if report.when == "setup"]
    return reports[setups[-1] :] if setups else reports


# the phases of a test, by which the title pytest gives a section it captured of one ends
_PHASES = ("setup", "call", "teardown")


def _section_of(section, phase=None):
    """The attributes a `testStdErr` that holds a section by writes is marked with, so that the
    section is told from what the test wrote, which can hold its heading: `bySection`, what it is,
    and `phase`, the phase of the test it is of, where it is of one."""
    marked = {"bySection": section}
    if phase in _PHASES:
        marked["phase"] = phase
    return marked


def _captured(title):
    # the attributes of a section pytest captured of a test under `title`, which pytest writes
    # `Captured <what> <phase>`
    what, _, phase = title.rpartition(" ")
    if phase not in _PHASES or not what.startswith("Captured "):
        return _section_of(title)
    return _section_of(what[len("Captured ") :], phase)


class _Library:
    """Which files are no part of the project: python's standard library, the environment's
    installed packages, and by's own python, which runs the program. A file is of one as python
    names it, as the environment names the directory, or with each of their links resolved: an
    installed package can be a link out of the directory, as uv's `link-mode=symlink` and nix
    install one."""

    def __init__(self):
        paths = _get_paths()
        directories = {paths[key] for key in ("stdlib", "platstdlib", "purelib", "platlib")}
        directories.update(_getsitepackages())
        if _ENABLE_USER_SITE:
            directories.add(_getusersitepackages())
        self._directories = tuple(
            {
                _join(resolve(directory), "")
                for directory in directories
                for resolve in (_abspath, _realpath)
            }
        )
        own = [*_by_runner._MACHINERY, *_by_runner.BY_CODE]
        self._own = {resolve(path) for path in own for resolve in (_abspath, _realpath)}
        # what each file and line was found to be, which a test logging a record a line asks
        # again of each
        self._located = {}
        self._held = {}

    def located(self, path, line):
        """Where the 1-based `line` of a file python names `path` is in the project, and a file
        python names by no path, as it names code it holds rather than reads, as it names it."""
        key = (path, line)
        known = self._located.get(key)
        if known is None:
            if _isabs(path):
                file, line = _by_teamcity.place(path, line)
                known = {"file": file, "line": line}
            else:
                known = {"file": path, "line": line}
            self._located[key] = known
        return known

    def _holds(self, path):
        held = self._held.get(path)
        if held is None:
            held = any(
                found in self._own or found.startswith(self._directories)
                for found in (_abspath(path), _realpath(path))
            )
            self._held[path] = held
        return held

    def place(self, frame):
        """Where a frame `_Details` or `_Reasons` sent is: its file named as the project names
        it, its function, whether it is of no part of the project, in a file of none or code python
        holds rather than reads, as it holds modules of its standard library, whether it is the
        test's own, and what its function stands for where the transpiler wrote or renamed it (see
        `_Generated`)."""
        path = frame["file"]
        library = self._holds(path) if _isabs(path) else frame.get("frozen", False)
        placed = {
            **self.located(path, frame["line"]),
            "function": frame["function"],
            "library": library,
            "test": frame["test"],
        }
        placed.update({key: frame[key] for key in _GENERATED_KEYS if key in frame})
        return placed

    def frame(self, frame):
        # a frame `_Details` sent, where it is and the arguments and locals pytest wrote of it
        return {**self.place(frame), "args": frame["args"], "locals": frame["locals"]}


class _LivePhases:
    """Keeps the phase a test's live log is logging in while the report of a subtest of it is
    reported: pytest's logging plugin logs what is logged after a report it is given under
    `logreport`, as it is given each phase's report as the phase ends, but the test a subtest is
    of goes on in its phase."""

    def __init__(self, teamcity):
        self._teamcity = teamcity

    @pytest.hookimpl(wrapper=True, tryfirst=True)
    def pytest_runtest_logreport(self, report):
        teamcity = self._teamcity
        test = teamcity._held
        if test is None or not _is_subtest(report):
            return (yield)
        when, shown, sent = teamcity._live_when, teamcity._live_shown, teamcity._live_sent
        try:
            return (yield)
        finally:
            if teamcity._held is test and teamcity._live_when != when:
                # the phase's title is written again after a record logged under another
                teamcity._live_when = when
                teamcity._live_shown = shown and teamcity._live_sent == sent


def _subtest_name(report):
    """What a subtest is named by in its test: its own part of pytest's head line of its report,
    `[item] (i=0)`, of what it was given, and `<subtest>` for one given nothing."""
    context = getattr(report, "context", None)
    if context is not None and context.msg is None and not context.kwargs:
        return "<subtest>"
    # pytest 9's, and pytest-subtests'
    describe = getattr(report, "_sub_test_description", None) or getattr(
        report, "sub_test_description"
    )
    return describe()


# what `_given` could not read of a subtest, and what `_keywords` reads more than one way
_UNREAD, _AMBIGUOUS = object(), object()


def _given(report, heading):
    """What a subtest was given, as `heading`, what `_subtest_name` named it by, writes it: `msg`,
    its message, `None` where its report holds none, and `params`, the text the heading writes of
    each keyword it was given, by its name, in the order the heading writes them. pytest 9.1 and
    later write the `saferepr` pytest made of each value as the subtest ran, pytest 9.0 a
    `saferepr` and pytest-subtests a `repr` of the value, each made as the heading is.

    The heading is `[<msg>] (<name>=<text>, ...)`, `(<name>=<text>, ...)`, `[<msg>]` or
    `(<subtest>)`, and each is read off it: nothing is called of what the subtest was given. Each
    implementation writes a message that is a `str` as it is, and pytest 9 one that is not as
    `format` writes it, which is read off the heading too. What the heading does not write, as
    pytest-subtests writes no message that is not a `str`, or writes so that it reads more than one
    way, is left out."""
    context = report.context
    msg, names = context.msg, [*context.kwargs]
    given = {"msg": None if msg is None else _UNREAD, "params": _UNREAD}
    if not names:
        given["params"] = {}
        if msg is not None and heading.startswith("[") and heading.endswith("]"):
            given["msg"] = heading[1:-1]
    elif heading.endswith(")"):
        # where the keywords can start: the heading's start, or after the message
        if msg is None:
            starts = [0]
        elif type(msg) is str:
            written = f"[{msg}] "
            starts = [len(written)] if heading.startswith(written) else []
        else:
            starts = [0, *(at + len("] ") for at in _found(heading, "] (", 0))]
        read = [
            (start, _keywords(heading[start + 1 : -1], names))
            for start in starts
            if heading.startswith("(", start)
        ]
        read = [(start, reading) for start, reading in read if reading is not None]
        if len(read) == 1:
            start, reading = read[0]
            if given["msg"] is _UNREAD and start:
                given["msg"] = heading[1 : start - len("] ")]
            if reading is not _AMBIGUOUS:
                given["params"] = dict(reading)
    return {key: told for key, told in given.items() if told is not _UNREAD}


def _keywords(body, names):
    """The text `body`, `<name>=<text>, <name>=<text>, ...`, writes of each of `names`, each name
    once, a list of each name and its text in the order written: `None` where it reads no such way,
    and `_AMBIGUOUS` where it reads more than one.

    A name that holds no `,` or `=`, as a keyword argument's does, starts `body` as `<name>=` or is
    written after another's text as `, <name>=`, and no two of those can overlap. So the name
    `body` starts with is the first, and each place each other name is written at is where its
    text starts: `body` reads one way where each other is written once, and more than one where
    one is written more than once. Names that hold either are not read."""
    if any("," in name or "=" in name for name in names):
        return None
    firsts = [name for name in names if body.startswith(f"{name}=")]
    if len(firsts) != 1:
        return None
    first = firsts[0]
    start = len(first) + len("=")
    places = []
    for name in names:
        if name == first:
            continue
        found = body.find(f", {name}=", start)
        if found == -1:
            return None
        if body.find(f", {name}=", found + 1) != -1:
            return _AMBIGUOUS
        places.append((found, name))
    reading = []
    name = first
    for found, after in sorted(places):
        reading.append((name, body[start:found]))
        name, start = after, found + len(f", {after}=")
    reading.append((name, body[start:]))
    return reading


def _found(text, part, start):
    # each place in `text` from `start` that `part` starts at
    at = text.find(part, start)
    while at != -1:
        yield at
        at = text.find(part, at + 1)


def _head_line(report):
    # what pytest heads the report with in its terminal report
    return report.head_line or "test session"


def _section(title, content):
    # a section of what pytest captured of a test, headed as pytest heads it
    return f"----- {title} -----\n{content}" + ("" if content.endswith("\n") else "\n")


def _is_subtest(report):
    """Whether `report` is a subtest's, of pytest's own `subtests` or of pytest-subtests."""
    for module, name in (
        ("_pytest.subtests", "SubtestReport"),
        ("pytest_subtests.plugin", "SubTestReport"),
    ):
        # a report is of a module's class only once the module is imported
        report_class = getattr(sys.modules.get(module), name, None)
        if report_class is not None and isinstance(report, report_class):
            return True
    return False


class _NoTestLines:
    """Has pytest's terminal reporter write no line of a test as it runs: each test is sent, and
    its line would be its output.

    pytest asks `pytest_report_teststatus` what to write of a report, and writes nothing for a
    report it is answered no letter and no word for, counting it as the category it is answered.
    It is answered that while a report is being reported: a plugin of its own that asks of a
    report in `pytest_runtest_logreport` is answered it too, and one that asks later, as a
    summary does, is answered what pytest would."""

    def __init__(self):
        self._reporting = 0

    @pytest.hookimpl(wrapper=True, tryfirst=True)
    def pytest_runtest_logreport(self, report):
        self._reporting += 1
        try:
            return (yield)
        finally:
            self._reporting -= 1

    @pytest.hookimpl(wrapper=True)
    def pytest_report_teststatus(self, report, config):
        status = yield
        if not self._reporting or status is None:
            return status
        return status[0], "", ""


def _leave_the_tests(terminal, warned):
    """Has pytest's terminal reporter `terminal` leave each test to the messages that are sent of
    it: no line `-v` writes of a test as it starts, no section of a test's failure or output, and
    no line of a test in the short summary. `warned` counts the warnings sent with a test, which
    the warnings summary leaves out. The reporter's hooks were bound to it as it was registered,
    and what they call of it is looked up on its class, which is the one replaced: a reporter a
    plugin replaced pytest's with, as pytest-sugar does, has its own of these replaced too."""

    class Quiet(type(terminal)):
        # the line `-v` writes of a test as it starts
        @property
        def showlongtestinfo(self):
            return False

        def summary_errors(self):
            pass

        def summary_failures(self):
            pass

        def summary_xfailures(self):
            pass

        def summary_passes(self):
            pass

        def summary_xpasses(self):
            pass

        def short_test_summary(self):
            pass

        def summary_warnings(self):
            every = self.stats.get("warnings")
            if not every:
                return super().summary_warnings()
            sent = collections.Counter(warned)
            kept = []
            for warning in every:
                if sent[warning.nodeid, warning.message] > 0:
                    sent[warning.nodeid, warning.message] -= 1
                else:
                    kept.append(warning)
            if not kept and self.hasopt("w") and self._already_displayed_warnings is None:
                # pytest's own count of the warnings it has written, by which it titles those
                # raised as it writes its summary the final ones
                self._already_displayed_warnings = 0
                return None
            # the counts are of every warning
            self.stats["warnings"] = kept
            try:
                return super().summary_warnings()
            finally:
                self.stats["warnings"] = every

    terminal.__class__ = Quiet
    # the path of a test's file, which pytest writes as the first of its tests starts without `-v`
    terminal.showfspath = False
    # how far the run is, which pytest 8.0 writes as its last test finishes
    terminal._show_progress_info = False


def _ended(running):
    phases = running["phases"]
    return bool(phases) and (running["said"] or phases[-1].when == "teardown")


def _is_of(running, report):
    # two tests can have one node id, and pytest-xdist numbers each
    index = getattr(report, "item_index", None)
    return report.nodeid == running["nodeid"] and (
        index is None or running["index"] is None or index == running["index"]
    )


def _worker(report):
    # the pytest-xdist worker a report is of, which it names by the node it came from
    gateway = getattr(getattr(report, "node", None), "gateway", None)
    return getattr(gateway, "id", None)


def _crash(report):
    # the error's own line, as pytest's summary shows it, or the last of what it wrote
    crash = getattr(report.longrepr, "reprcrash", None)
    if crash is not None:
        return crash.message
    lines = str(report.longrepr).strip().splitlines()
    return lines[-1] if lines else ""


def _skip_reason(report):
    if hasattr(report, "wasxfail"):
        return f"expected failure: {report.wasxfail}" if report.wasxfail else "expected failure"
    # pytest's skip is a (path, line, reason) triple
    if isinstance(report.longrepr, tuple) and len(report.longrepr) == 3:
        return report.longrepr[2]
    return str(report.longrepr)
"###;

/// the distribution that names `_by_pytest` as a pytest plugin. pytest loads the
/// plugins every distribution `importlib.metadata` finds declares, and the runner's
/// finder of by's own modules finds this one in the process `by run` starts, and in
/// any python started in it: the plugin is loaded wherever pytest can import it, and
/// nowhere it cannot.
/// `PYTEST_DISABLE_PLUGIN_AUTOLOAD` turns it off with every other plugin, and
/// `-p _by_pytest` turns it back on
const BY_PYTEST_DISTRIBUTION_DIR: &str = "_by_pytest-0.dist-info";

const BY_PYTEST_DISTRIBUTION: [(&str, &str); 2] = [
    (
        "METADATA",
        "Metadata-Version: 2.1\nName: by-pytest\nVersion: 0\n",
    ),
    ("entry_points.txt", "[pytest11]\nby = _by_pytest\n"),
];

/// the reporter of a run of django's tests, which the runner gives django's `test` command once the
/// program imports it, for an IDE that reads the run as service messages
const BY_DJANGO_FILENAME: &str = "_by_django.py";

const BY_DJANGO_SRC: &str = r##"# generated by `by run` — reports a run of `manage.py test` to an IDE's test runner
import ast
import functools
import importlib.util
import os
import select
import sys
import threading
import time
import traceback
import unittest
import weakref

from django.core.management.base import CommandError
from django.test.runner import DiscoverRunner, iter_test_cases

import _by_runner
import _by_teamcity

# the calls the messages are written with, as they are before a test can replace them
_write, _select = os.write, select.select


def report(command):
    """Have `command`, django's `test` command's module, report the run when the runner it is
    configured with is django's own. A project's own runner, the `TEST_RUNNER` setting's or
    `--testrunner`'s, a subclass of django's among them, is left as it is. The first run of the
    process is the one reported: one a test makes in it is the test's, whether the run is this
    command's or pytest's."""
    get_runner = command.get_runner

    class ReportingRunner(_ReportingRunner):
        def __init__(self, *args, **kwargs):
            try:
                self._report = _Report() if _by_teamcity.is_reporter(_by_teamcity.taken()) else None
            except ValueError as error:
                raise CommandError(str(error)) from None
            super().__init__(*args, **kwargs)

    def get_reporting_runner(settings, test_runner_class=None):
        runner = get_runner(settings, test_runner_class)
        return ReportingRunner if runner is DiscoverRunner else runner

    command.get_runner = get_reporting_runner


class _ReportingRunner(DiscoverRunner):
    """Django's own runner, reporting the run beside what it writes when there is a report."""

    def run_tests(self, *args, **kwargs):
        if self._report is not None:
            # the workers of a parallel run write to the stream whenever they do
            self._report.begun(shared=self.parallel > 1)
        return super().run_tests(*args, **kwargs)

    def load_tests_for_label(self, label, discover_kwargs):
        tests = super().load_tests_for_label(label, discover_kwargs)
        if self._report is not None and tests is not None:
            self._report.loaded(tests, label)
        return tests

    def get_resultclass(self):
        result_class = super().get_resultclass()
        if self._report is None:
            return result_class
        return _reporting_result(
            result_class or unittest.TextTestResult,
            self._report,
            # the tests of a parallel run are reported once the process that ran them has, all of
            # its class's together, and only what unittest measured says how long one took
            measures=self.parallel <= 1,
        )

    def get_test_runner_kwargs(self):
        kwargs = super().get_test_runner_kwargs()
        if self._report is not None:
            # what the runner writes is its own, never the test's it is running
            kwargs["stream"] = self._report.stderr
        return kwargs

    def run_suite(self, suite, **kwargs):
        if self._report is None:
            return super().run_suite(suite, **kwargs)
        self._report.collected(suite)
        with self._report.comparisons:
            # `--buffer` is unittest's own capture of each test's output, which it shows with a
            # failure and otherwise discards, as it was asked to
            if self.buffer:
                return super().run_suite(suite, **kwargs)
            with self._report.capturing():
                return super().run_suite(suite, **kwargs)


def _reporting_result(result_class, report, measures):
    """`result_class`, the class of the result the runner was to collect, reporting to `report`
    beside it."""

    class ReportingResult(result_class):
        def startTest(self, test):
            super().startTest(test)
            report.started(test, time.perf_counter() if measures else None)

        def addDuration(self, test, elapsed):
            super().addDuration(test, elapsed)
            report.took(test, elapsed)

        def stopTest(self, test):
            super().stopTest(test)
            report.stopped(test)

        def stopTestRun(self):
            super().stopTestRun()
            report.ended()

        def addSuccess(self, test):
            super().addSuccess(test)
            report.passed(test)

        def addError(self, test, err):
            self._failed(test, test, err, lambda: super(ReportingResult, self).addError(test, err))

        def addFailure(self, test, err):
            self._failed(
                test, test, err, lambda: super(ReportingResult, self).addFailure(test, err)
            )

        def addSubTest(self, test, subtest, err):
            def add():
                super(ReportingResult, self).addSubTest(test, subtest, err)

            if err is None:
                add()
            else:
                self._failed(test, subtest, err, add)

        def _failed(self, test, part, err, add):
            # what was compared is found before unittest takes its own frames off the traceback,
            # and the traceback is the one unittest writes
            compared = report.comparisons.of(err)
            before = len(self.failures), len(self.errors)
            add()
            if len(self.failures) > before[0]:
                details, error = self.failures[-1][1], False
            elif len(self.errors) > before[1]:
                details, error = self.errors[-1][1], True
            else:
                details, error = None, True
            report.failed(test, part, err, details, compared, error)

        def addSkip(self, test, reason):
            super().addSkip(test, reason)
            report.skipped(test, reason)

        def addExpectedFailure(self, test, err):
            super().addExpectedFailure(test, err)
            report.skipped(test, "expected failure")

        def addUnexpectedSuccess(self, test):
            super().addUnexpectedSuccess(test)
            report.unexpected(test)

    return ReportingResult


def _line(err):
    # the error's own line, the first that is not indented: the place of a syntax error is written
    # above it, and an `assertEqual` of two strings goes on to show where they differ
    for line in "".join(traceback.format_exception_only(err[0], err[1])).splitlines():
        if line.strip() and not line[0].isspace():
            return line.strip()
    return err[0].__name__


# unittest's own assertions that two values are equal, which write the values into their message as
# they fail. `assertEqual` and the others call one of these
_EQUALITIES = frozenset(
    getattr(unittest.TestCase, name).__code__
    for name in (
        "_baseAssertEqual",
        "assertMultiLineEqual",
        "assertSequenceEqual",
        "assertDictEqual",
    )
    if hasattr(unittest.TestCase, name)
)


class _Written:
    """What a value was written as, which is how it is written from then on."""

    def __init__(self, text):
        self._text = text

    def __repr__(self):
        return self._text


class _Comparisons:
    """While entered, keeps what unittest writes of the two values an assertion that they are equal
    has failed on, as it writes it.

    The values are written then, by unittest, and never again: to write a value can do what a test
    would see, a query for one, and by the time the failure is reported it can have changed, or no
    longer be one that can be written."""

    def __init__(self):
        self._kept = {}
        # what the assertion that failed last compared: the frame it is in, by its identity, code and
        # line, how the values are written, and how `pprint` wrote them, where the assertion shows
        # what differs
        self._last = None

    def __enter__(self):
        case = unittest.case
        if hasattr(case, "_common_shorten_repr") and hasattr(case, "pprint"):
            self._kept = {name: getattr(case, name) for name in ("_common_shorten_repr", "pprint")}
            case._common_shorten_repr = self._shorten
            case.pprint = self

    def __exit__(self, *exc_info):
        for name, kept in self._kept.items():
            setattr(unittest.case, name, kept)
        self._kept = {}

    def _shorten(self, *args):
        shorten = self._kept["_common_shorten_repr"]
        frame = sys._getframe(1)
        if len(args) != 2 or frame.f_code not in _EQUALITIES:
            return shorten(*args)
        texts = [unittest.util.safe_repr(arg) for arg in args]
        shortened = shorten(*map(_Written, texts))
        if all(isinstance(arg, str) for arg in args):
            texts = [str.__str__(arg) for arg in args]
        last = self._last
        # an assertion on sequences writes the first elements that differ after the sequences
        if last is None or last[:2] != (id(frame), frame.f_code) or last[2] == frame.f_lineno:
            self._last = (id(frame), frame.f_code, frame.f_lineno, texts, [])
        return shortened

    def __getattr__(self, name):
        return getattr(self._kept["pprint"], name)

    def pformat(self, object, *args, **kwargs):
        written = self._kept["pprint"].pformat(object, *args, **kwargs)
        frame = sys._getframe(1)
        last = self._last
        if last is not None and last[:2] == (id(frame), frame.f_code):
            last[4].append(written)
        return written

    def of(self, err):
        """How the two values the assertion that raised `err` compared were written, or `None`.

        The assertion's frame is one of the traceback's, so no other that ran since has its
        identity. An error another process raised has no such frame."""
        last = self._last
        tb = err[2]
        if last is None or tb is None or not isinstance(err[1], AssertionError):
            return None
        found = False
        while True:
            frame = tb.tb_frame
            found = found or (id(frame), frame.f_code) == last[:2]
            if tb.tb_next is None:
                break
            tb = tb.tb_next
        # one raised by what the assertion called, to write a value say, is not the assertion's
        if not found or tb.tb_frame.f_globals.get("__name__") != "unittest.case":
            return None
        texts, pretty = last[3], last[4]
        return tuple(pretty if len(pretty) == 2 else texts)


class _Node:
    """A node of the run's tree: a file, a class, or a test."""

    def __init__(self, id, parent, name, location=None, metainfo=None):
        # what it is told from the others of the run by, and the id the messages of it have once it
        # is started, which is that of one node alone
        self.id = id
        self.written = None
        # the node it is under, `None` for one at the top
        self.parent = parent
        self.name = name
        self.location = location
        # the node id the test is run again by
        self.metainfo = metainfo
        self.started_at = None
        self.elapsed = None
        # each failure of the test: its line, its traceback, what it compared, and whether it is
        # an error rather than a failure
        self.passed = False
        self.failures = []
        self.skips = []


def _reports(method):
    """`method` of a report, one the run calls. None of what goes wrong as the run is reported is
    the run's: a test's own code, its `id` say, is called to name it."""

    @functools.wraps(method)
    def reporting(self, *args, **kwargs):
        with self._lock:
            self._entered += 1
            # whatever ran since the last message can have left the stream inside a line
            if self._entered == 1:
                self._at_line_start = False
            try:
                return method(self, *args, **kwargs)
            except KeyboardInterrupt:
                raise
            except BaseException:
                return None
            finally:
                self._entered -= 1

    return reporting


class _Report:
    """The service messages of a run, written to standard output.

    Every node has a `nodeId` and a `parentNodeId`, which is how the tree is built: the tests of a
    file, whose classes the runner orders by their kind, and of a parallel run are not together.
    A node's id is the one pytest would give it, the project file relative to the project and the
    names in it, and a test's is also its `metainfo`, by which it is run again.
    """

    def __init__(self):
        self._lock = threading.RLock()
        self._entered = 0
        self._at_line_start = False
        # whether other processes of the run write to the stream
        self._shared = False
        self._output = _Output(sys.stdout)
        self._stdout = _Stream(sys.stdout, self, "testStdOut")
        self.stderr = _Stream(sys.stderr, self, "testStdErr")
        self.comparisons = _Comparisons()
        # each test that stands for one that could not be loaded, and the label it was asked for by
        self._labels = {}
        # each class and module of the run, by the name unittest gives a failure of its fixtures
        self._holders = {}
        # the suites open, by their ids, and how many of the tests in each are yet to end
        self._suites = {}
        self._remaining = {}
        # the suites with none left to end, which a fixture that ends them can still fail in
        self._spent = []
        # the nodes of the tests running, by the test
        self._running = {}
        self._ids = _by_teamcity.Ids()
        # the ids of the tests the run was stopped in, by an interrupt say, which have no outcome,
        # and of the suites they are in
        self._stopped = set()
        _REPORTS.add(self)

    def message(self, kind, **attributes):
        line = _by_teamcity.message(kind, **attributes)
        # a service message is a line of its own
        self._output.write(line if self._at_line_start and not self._shared else "\n" + line)
        self._at_line_start = True

    def _attributes(self, node):
        # the suite it is in is open, and is the one of its id that is
        parent = None if node.parent is None else self._suites[node.parent.id]
        return {
            "name": node.name,
            "nodeId": node.written,
            "parentNodeId": _by_teamcity.ROOT if parent is None else parent.written,
        }

    def capturing(self):
        return _Capturing((self._stdout, self.stderr))

    @_reports
    def begun(self, shared):
        self._shared = shared
        self.message("enteredTheMatrix")

    @_reports
    def loaded(self, tests, label):
        for test in iter_test_cases(tests):
            if isinstance(test, unittest.loader._FailedTest):
                self._labels.setdefault(id(test), (test, label))

    @_reports
    def collected(self, suite):
        tests = list(iter_test_cases(suite))
        self.message("testCount", count=str(len(tests)))
        for test in tests:
            cls = type(test)
            self._holders[f"{cls.__module__}.{cls.__qualname__}"] = lambda cls=cls: _class_node(cls)
            self._holders[cls.__module__] = lambda cls=cls: _module_node(cls)
            suite = self._place(test).parent
            while suite is not None:
                self._remaining[suite.id] = self._remaining.get(suite.id, 0) + 1
                suite = suite.parent

    def _place(self, test):
        try:
            return _test_node(test, self._labels.get(id(test), (test, None))[1])
        except Exception:
            # what names the test is the project's own code
            return _unplaced(test)

    def _opened(self, node):
        # the suite `node` is, opened with those it is in before the first node under it
        if node is None or node.id in self._suites:
            return
        self._opened(node.parent)
        node.written = self._ids.of(node.id)
        self._suites[node.id] = node
        self.message("testSuiteStarted", **self._attributes(node), locationHint=node.location)

    def _closed(self, node):
        opened = self._suites.get(node.id)
        if opened is None:
            return
        # one opened again in it, for a fixture that failed once its tests had ended, say
        for within in reversed(list(self._suites.values())):
            if within.parent is not None and within.parent.id == node.id:
                self._closed(within)
        self.message("testSuiteFinished", **self._attributes(opened))
        del self._suites[node.id]

    def _start(self, node):
        node.written = self._ids.of(node.id)
        within = set()
        suite = node.parent
        while suite is not None:
            within.add(suite.id)
            suite = suite.parent
        for spent in self._spent:
            if spent.id not in within:
                self._closed(spent)
        self._spent = [spent for spent in self._spent if spent.id in within]
        self._opened(node.parent)
        self.message(
            "testStarted", **self._attributes(node), locationHint=node.location, metainfo=node.metainfo
        )

    def _finish(self, node):
        if node.failures:
            line, _, compared, error = node.failures[0]
            attributes = {"error": "true"} if error else {}
            if compared is not None:
                actual, expected = compared
                attributes = {"type": "comparisonFailure", "expected": expected, "actual": actual}
            self.message(
                "testFailed",
                **self._attributes(node),
                message=line,
                details="\n\n".join(details for _, details, _, _ in node.failures).strip() or None,
                **attributes,
            )
        elif node.skips:
            self.message("testIgnored", **self._attributes(node), message=node.skips[0])
        duration = node.elapsed
        if duration is None and node.started_at is not None:
            duration = time.perf_counter() - node.started_at
        self.message(
            "testFinished",
            **self._attributes(node),
            duration=None if duration is None else str(int(duration * 1000)),
        )

    @_reports
    def started(self, test, now):
        node = self._place(test)
        self._running[id(test)] = node
        self._start(node)
        node.started_at = now

    @_reports
    def took(self, test, elapsed):
        node = self._running.get(id(test))
        if node is not None:
            node.elapsed = elapsed

    @_reports
    def stopped(self, test):
        self._flush()
        node = self._running.pop(id(test), None)
        if node is None:
            return
        if not (node.passed or node.failures or node.skips):
            while node is not None:
                self._stopped.add(node.id)
                node = node.parent
            return
        self._finish(node)
        suite = node.parent
        while suite is not None:
            left = self._remaining[suite.id] = self._remaining.get(suite.id, 0) - 1
            if left == 0:
                self._spent.append(suite)
            suite = suite.parent

    @_reports
    def ended(self):
        self._flush()
        for node in reversed(list(self._suites.values())):
            if node.id not in self._stopped:
                self._closed(node)

    @_reports
    def passed(self, test):
        node = self._running.get(id(test))
        if node is not None:
            node.passed = True

    @_reports
    def failed(self, test, part, err, details, compared, error):
        line = _line(err)
        if details is None:
            details = "".join(traceback.format_exception(*err))
        described = _described(test, part)
        if described is not None:
            line = f"{described} {line}"
            details = f"{described}\n{details}"
        self._outcome(test, "failures", (line, details, compared, error))

    @_reports
    def unexpected(self, test):
        self._outcome(test, "failures", ("unexpected success", "", None, False))

    @_reports
    def skipped(self, part, reason):
        test = part.test_case if isinstance(part, unittest.case._SubTest) else part
        described = _described(test, part)
        self._outcome(test, "skips", reason if described is None else f"{described} {reason}")

    def _outcome(self, test, kind, outcome):
        running = self._running.get(id(test))
        if running is not None:
            getattr(running, kind).append(outcome)
            return
        # the fixtures of a class or a module, which are no test's: a test of their own under it
        node = self._fixture_node(test)
        self._start(node)
        getattr(node, kind).append(outcome)
        self._finish(node)

    def _fixture_node(self, test):
        if isinstance(test, unittest.suite._ErrorHolder):
            # `setUpClass (polls.tests.QuestionTests)`, `tearDownModule (polls.tests)`
            name, _, held = test.id().partition(" (")
            holder = self._holders.get(held[:-1])
            suite = None if holder is None else holder()
        else:
            # a parallel run says only which test of the class ran last
            name, suite = "class or module fixture", self._place(test).parent
        if suite is None:
            return _Node(test.id(), None, test.id())
        # run again by what it is the fixture of
        return _Node(f"{suite.id}::{name}", suite, name, suite.location, suite.id)

    def _flush(self):
        self._stdout.end()
        self.stderr.end()

    @_reports
    def output(self, kind, text):
        """Report `text` as what the test running wrote. `False` when no one test is, and it is
        the run's."""
        if len(self._running) != 1:
            return False
        (node,) = self._running.values()
        self.message(kind, **self._attributes(node), out=text)
        return True

    def forked(self):
        """Report nothing more, in a process forked of the one the run is in: what it writes is
        written to the streams, as what any other process of the test's writes is."""
        self._lock = threading.RLock()
        self._entered = 0
        self._running = {}
        self._output.closed = True
        self._stdout.release()
        self.stderr.release()


# the reports there are, which a fork of the process takes no part in
_REPORTS = weakref.WeakSet()

if hasattr(os, "register_at_fork"):
    os.register_at_fork(after_in_child=lambda: [report.forked() for report in list(_REPORTS)])


def _described(test, part):
    # what tells a subtest apart from the others of its test, `(i=1)`, and `None` for the test
    if part is test:
        return None
    try:
        return part.id()[len(test.id()) :].strip()
    except Exception:
        # a parameter of the subtest's that cannot be written
        return "(subtest)"


class _Output:
    """Where the messages are written: what `stream` writes to, for as long as the run is, whatever
    a test makes of the stream, which it can close, detach or replace."""

    def __init__(self, stream):
        self.closed = False
        self._stream_write = stream.write
        self._stream_flush = stream.flush
        try:
            self._descriptor = os.dup(stream.fileno())
        except (AttributeError, OSError, ValueError):
            # a stream of no file, an in-memory one
            self._descriptor = None

    def write(self, text):
        if self.closed:
            return
        try:
            # what was written to the stream before is before this
            self._stream_flush()
        except Exception:
            pass
        # ascii can be written whatever the encoding of the stream and whatever a test's text holds
        pending = text.encode("ascii", "by_teamcity")
        if self._descriptor is None:
            self._stream_write(pending.decode("ascii"))
            self._stream_flush()
            return
        while pending:
            try:
                pending = pending[_write(self._descriptor, pending) :]
            except BlockingIOError:
                _select([], [self._descriptor], [])
            except OSError:
                # nothing reads it
                self.closed = True
                return


class _Capturing:
    """While entered, what is written to the streams while a test runs is the test's."""

    def __init__(self, streams):
        self._streams = streams

    def __enter__(self):
        for stream in self._streams:
            stream.capture()

    def __exit__(self, *exc_info):
        for stream in self._streams:
            stream.release()


class _Stream:
    """`stream`, standard output or standard error, as the runner writes to it.

    What is written to it while a test runs is the test's, a line at a time, and as it is written:
    by the test, and by whatever else holds the stream, as a logging handler configured before the
    run does. So it is the stream's own `write` that is replaced, rather than the stream. A write
    the stream would refuse is refused as it would refuse it.
    """

    def __init__(self, stream, report, kind):
        self._stream = stream
        self._report = report
        self._kind = kind
        self._write = stream.write
        self._flush_stream = stream.flush
        self._captures = False
        # what of the line being written is the test's and not reported yet
        self._pending = ""

    def __getattr__(self, name):
        return getattr(self._stream, name)

    def write(self, text):
        # what is the run's own, as it is
        return self._write(text)

    def flush(self):
        self._flush_stream()

    def capture(self):
        try:
            self._stream.write = self._captured
            self._stream.flush = self._flushed
        except AttributeError:
            # a stream whose methods cannot be replaced, whose output is the run's
            return
        self._captures = True

    def release(self):
        if self._captures:
            self._stream.write = self._write
            self._stream.flush = self._flush_stream
            self._captures = False

    def _captured(self, text):
        if not isinstance(text, str) or not self._report._running:
            return self._write(text)
        # what a closed or a detached stream raises
        self._write("")
        self._keep(self._as_written(text))
        return len(text)

    def _as_written(self, text):
        # `text` as the stream would write it, and what it raises for text it cannot encode
        encoding = getattr(self._stream, "encoding", None)
        if not isinstance(encoding, str):
            return text
        errors = getattr(self._stream, "errors", None) or "strict"
        return text.encode(encoding, errors).decode(encoding, "backslashreplace")

    def _keep(self, text):
        with self._report._lock:
            lines, newline, rest = (self._pending + text).rpartition("\n")
            self._pending = rest
            if newline:
                self._say(lines + newline)

    def _flushed(self):
        self.end()
        self._flush_stream()

    def end(self):
        """Report what is pending, a line the test has not ended, or asked to be shown."""
        with self._report._lock:
            pending, self._pending = self._pending, ""
            if pending:
                self._say(pending)

    def _say(self, text):
        if self._report.output(self._kind, text) is not False:
            return
        try:
            self._write(text)
        except Exception:
            pass


def _test_node(test, label):
    if isinstance(test, unittest.loader._FailedTest):
        return _failed_node(test, label)
    if type(test).__module__ == "unittest.loader":
        # a module that raised `SkipTest` as it was imported, by its dotted name
        return _unloaded_node(test._testMethodName) or _unplaced(test)
    doctest = sys.modules.get("doctest")
    if doctest is not None and isinstance(test, doctest.DocTestCase):
        example = test._dt_test
        line = None if example.lineno is None else example.lineno + 1
        return _named_node(test.id(), example.filename, line)
    if isinstance(test, unittest.FunctionTestCase):
        code = getattr(test._testFunc, "__code__", None)
        if code is None:
            return _unplaced(test)
        return _named_node(test.id(), code.co_filename, code.co_firstlineno)
    if not isinstance(test, unittest.TestCase):
        return _unplaced(test)
    suite = _class_node(type(test))
    if suite is None:
        return _unplaced(test)
    name = test._testMethodName
    id = f"{suite.id}::{name}"
    return _Node(id, suite, name, _by_teamcity.function_location(getattr(test, name, None)), id)


def _unplaced(test):
    # a test of no file, named by what unittest names it
    return _Node(test.id(), None, test.id())


def _named_node(name, path, line):
    # the test `name` of the file at `path`, which is in no class
    if path is None or not os.path.isfile(path):
        return _Node(name, None, name)
    suite = _file_node(path)
    id = f"{suite.id}::{name}"
    return _Node(id, suite, name, _by_teamcity.location(path, line), id)


def _file_node(path):
    name = _by_teamcity.file_name(path)
    return _Node(name, None, name, _by_teamcity.location(path), name)


def _module_node(cls):
    module = sys.modules.get(cls.__module__)
    path = getattr(module, "__file__", None)
    return None if path is None else _file_node(path)


def _class_node(cls):
    node = _module_node(cls)
    if node is None:
        return None
    for name in cls.__qualname__.split("."):
        id = f"{node.id}::{name}"
        node = _Node(id, node, name, node.location, id)
    node.location = _class_location(cls)
    return node


def _class_location(cls):
    path = sys.modules[cls.__module__].__file__
    # what python records of where a class starts, from python 3.13 on
    line = cls.__dict__.get("__firstlineno__")
    if line is None:
        path, line = _class_line(path, cls.__qualname__)
    return _by_teamcity.location(path, line or None)


# the lines the classes of each file start on, by the file and the class's qualified name: `None`
# for a name more than one is written under
_CLASS_LINES = {}


def _class_line(path, qualname):
    # where the file at `path`, or the transpile of it, starts the class
    path = _by_runner.transpile_of(path) or path
    if path not in _CLASS_LINES:
        lines = _CLASS_LINES[path] = {}
        try:
            with open(path, "rb") as handle:
                tree = ast.parse(handle.read())
        except (OSError, SyntaxError, ValueError):
            return path, None
        pending = [(tree, "")]
        while pending:
            node, prefix = pending.pop()
            for child in ast.iter_child_nodes(node):
                if isinstance(child, ast.ClassDef):
                    name = prefix + child.name
                    first = min([child.lineno, *(d.lineno for d in child.decorator_list)])
                    lines[name] = None if name in lines else first
                    pending.append((child, name + "."))
                elif isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    pending.append((child, f"{prefix}{child.name}.<locals>."))
                else:
                    pending.append((child, prefix))
    return path, _CLASS_LINES[path].get(qualname)


def _failed_node(test, label):
    """The node of `test`, which unittest puts in the place of one it could not load, `label` being
    what it was asked to load: a module that could not be imported, found by discovery, or named by
    the label, or a class or a test the label names that there is none of.

    unittest names it by the one part of the label it got no further than: the first that is no
    attribute of what is before it, which starts with the longest of the label's beginnings that is
    a module. A test discovery put in the place of a module it names by the module."""
    name = test._testMethodName
    parts = (label or "").split(".")
    length = len(parts)
    while length and ".".join(parts[:length]) not in sys.modules:
        length -= 1
    reached = sys.modules[".".join(parts[:length])] if length else None
    index = length
    while length and index < len(parts) and hasattr(reached, parts[index]):
        reached = getattr(reached, parts[index])
        index += 1
    if index >= len(parts) or parts[index] != name:
        return _unloaded_node(name) or _unplaced(test)
    if index == length and (not length or hasattr(reached, "__path__")):
        unloaded = _unloaded_node(".".join(parts[: index + 1]))
        if unloaded is not None:
            return unloaded
    path = _module_path(".".join(parts[:length])) if length else None
    if path is None:
        return _unplaced(test)
    file = _file_node(path)
    id = "::".join([file.id, *parts[length : index + 1]])
    return _Node(id, file, name, file.location, id)


def _unloaded_node(dotted):
    # the node of the module `dotted`, which could not be imported, or `None` for one with no file
    # of the project's. it is run again by its file
    path = _module_path(dotted)
    if path is None:
        return None
    file = _file_node(path)
    last = dotted.rpartition(".")[2]
    return _Node(f"{file.id}::{last}", file, last, file.location, file.id)


def _module_path(dotted):
    # the project's file python imports the module `dotted` from, found without running it
    try:
        spec = importlib.util.find_spec(dotted)
    except Exception:
        # a package above it that cannot be imported, or a name that is no module's
        return None
    path = None if spec is None else spec.origin
    if path is None or not os.path.isfile(path):
        return None
    # a module of the standard library's or of an installed package's is nothing of the project's
    return path if _by_runner.is_project_module(path) else None
"##;

/// the coverage.py plugin `by run --coverage` measures with, which the runner
/// names by its module name
const BY_COVERAGE_PLUGIN_FILENAME: &str = "_by_coverage_plugin.py";

const BY_COVERAGE_PLUGIN_SRC: &str = r#"# generated by `by run` — the `.by` modules a run can leave out, for coverage.py
import os

import coverage

from _by_sourcemap import SOURCEMAP


class _ByModules(coverage.CoveragePlugin):
    """The `.by` files the run transpiled, as files coverage.py looks for
    under its `source` to report the ones that never ran, as it does a `.py`.

    It traces nothing: a `.by` module that runs is compiled under its `.by` path
    and lines, and measured like any python file."""

    def file_tracer(self, filename):
        return None

    def find_executable_files(self, src_dir):
        within = os.path.join(os.path.realpath(src_dir), "")
        for by_path, _ in SOURCEMAP.values():
            if os.path.join(os.path.realpath(os.path.dirname(by_path)), "").startswith(within):
                yield by_path


def coverage_init(reg, options):
    reg.add_file_tracer(_ByModules())
"#;

/// the runner's record of the project the program runs out of
const BY_PROJECT_FILENAME: &str = "_by_project.py";

/// what a program `by run` runs knows of its project beside its root
struct RunProject<'a> {
    /// the directories the checker reads as packages without an initializer, which the runner
    /// imports as packages whose initializer is empty
    packages: &'a BTreeSet<PathBuf>,
    /// the project directories a build lays out, see
    /// [`by_stage::staging::InPlaceLayout::directories`]
    directories: &'a BTreeSet<PathBuf>,
    /// the project files the build lays out as modules, see
    /// [`by_stage::staging::InPlaceLayout::modules`]
    modules: &'a BTreeSet<PathBuf>,
    /// what the directories the build lays out hold that it leaves out, see
    /// [`by_stage::staging::InPlaceLayout::left_out`]
    left_out: &'a BTreeSet<PathBuf>,
    /// the names python finds at the top, see [`by_stage::staging::InPlaceLayout::top_level`]
    top_level: &'a BTreeSet<String>,
    /// the project directories a build writes its copy of the runtime in, see
    /// [`by_stage::staging::InPlaceLayout::runtime_packages`]
    runtime_packages: &'a BTreeSet<PathBuf>,
    /// the extra paths the program is given ahead of its own `PYTHONPATH`, see
    /// [`by_stage::staging::InPlaceLayout::extra`]
    extra: &'a [PathBuf],
    /// the module roots it is given behind it, see [`by_stage::staging::InPlaceLayout::roots`]
    roots: &'a [PathBuf],
    /// the `by` that transpiled the program, which transpiles a `.by` saved while it runs again
    by: &'a Path,
    /// the modules `--compiled` built extensions of
    extensions: &'a [CompiledModule],
    /// each `.by` module that could not be transpiled, by its path, with what importing it raises,
    /// see [`by_stage::emit::Uncompilable`]
    uncompilable: &'a BTreeMap<String, serde_json::Value>,
}

/// the text of `_by_project.py`: the project's root and what [`RunProject`] holds
fn project_module(root: &Path, project: &RunProject<'_>) -> anyhow::Result<String> {
    // a json string is a python string literal, escapes included, and so is a json array of
    // strings a list literal
    let paths = |paths: &mut dyn Iterator<Item = &PathBuf>| -> anyhow::Result<String> {
        Ok(serde_json::to_string(
            &paths
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>(),
        )?)
    };
    let extensions: BTreeMap<String, [String; 3]> = project
        .extensions
        .iter()
        .map(|module| {
            (
                module.by_path.display().to_string(),
                [
                    module.name.clone(),
                    module.extension.display().to_string(),
                    module.digest.clone(),
                ],
            )
        })
        .collect();
    // `IN_PLACE` is read by no part of `by`, which runs every program in place. a debugger
    // reading the run directory, bpd, takes a project file that does not say `True` for one of a
    // program run out of a staged tree, as an older `by` ran them
    Ok(format!(
        "# generated by `by run` — the project this program runs from\n\
         ROOT = {}\n\
         IN_PLACE = True\n\
         PACKAGES = {}\n\
         DIRECTORIES = {}\n\
         MODULES = {}\n\
         LEFT_OUT = {}\n\
         TOP_LEVEL = {}\n\
         RUNTIME_PACKAGES = {}\n\
         EXTRA_PATHS = {}\n\
         ROOTS = {}\n\
         BY = {}\n\
         EXTENSIONS = {}\n\
         UNCOMPILABLE = {}\n\
         BUILD_MANIFEST = {}\n",
        serde_json::to_string(&root.display().to_string())?,
        paths(&mut project.packages.iter())?,
        paths(&mut project.directories.iter())?,
        paths(&mut project.modules.iter())?,
        paths(&mut project.left_out.iter())?,
        serde_json::to_string(&project.top_level)?,
        paths(&mut project.runtime_packages.iter())?,
        paths(&mut project.extra.iter())?,
        paths(&mut project.roots.iter())?,
        serde_json::to_string(&project.by.display().to_string())?,
        serde_json::to_string(&extensions)?,
        python_literal(&serde_json::to_value(project.uncompilable)?)?,
        serde_json::to_string(ty_module_resolver::BUILD_MANIFEST)?,
    ))
}

/// `value` as a python literal, which json's is but for `null`, `true` and `false`
fn python_literal(value: &serde_json::Value) -> anyhow::Result<String> {
    Ok(match value {
        serde_json::Value::Null => "None".to_owned(),
        serde_json::Value::Bool(true) => "True".to_owned(),
        serde_json::Value::Bool(false) => "False".to_owned(),
        serde_json::Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(python_literal)
                .collect::<anyhow::Result<Vec<_>>>()?
                .join(", ")
        ),
        serde_json::Value::Object(entries) => format!(
            "{{{}}}",
            entries
                .iter()
                .map(|(key, value)| {
                    Ok(format!(
                        "{}: {}",
                        serde_json::to_string(key)?,
                        python_literal(value)?
                    ))
                })
                .collect::<anyhow::Result<Vec<_>>>()?
                .join(", ")
        ),
        serde_json::Value::Number(_) | serde_json::Value::String(_) => {
            serde_json::to_string(value)?
        }
    })
}

/// where a run directory's `sitecustomize` is, in the directory a program run in place puts at the
/// head of `PYTHONPATH` for the pythons it starts
const BY_SITECUSTOMIZE_PATH: &str = "boot/sitecustomize.py";

/// where the module the `sitecustomize` imports is, beside it
const BY_BOOT_PATH: &str = "boot/_by_boot.py";

/// the `sitecustomize` of a program run in place: python's `site` imports the first one on
/// `sys.path`, which is this one in a python whose `PYTHONPATH` starts with its directory.
/// everything it does is in a module of its own, which does it once however often this runs: a
/// `sitecustomize` the environment has, which this runs in turn, may run this again, as one that
/// runs what it displaced does
const BY_SITECUSTOMIZE_SRC: &str =
    "# generated by `by run`, see _by_boot.py beside it\nimport _by_boot\n\n_by_boot.boot()\n";

/// the line [`BY_BOOT_SRC`] holds for the python the run's modules were transpiled for
const BOOT_VERSION_PLACEHOLDER: &str = "_MIN_VERSION = ()\n";

/// `_by_boot.py` beside a run's `sitecustomize`, for modules transpiled for `min_version`
fn boot_module(min_version: PythonVersion) -> String {
    BY_BOOT_SRC.replacen(
        BOOT_VERSION_PLACEHOLDER,
        &format!(
            "_MIN_VERSION = ({}, {})\n",
            min_version.major, min_version.minor
        ),
        1,
    )
}

/// what a run's `sitecustomize` runs. it is read by every python that has the directory in its
/// `PYTHONPATH`, which can be one the program was not transpiled for, and older than any `by`
/// supports, so it is plain ascii and holds nothing a python 3 cannot read
const BY_BOOT_SRC: &str = r#"# generated by `by run`. the program starts each python with the directory this is
# in at the head of its PYTHONPATH, where python's `site` finds the `sitecustomize` beside it
# first: this gives that python the import support of the run directory above it, so it imports
# the program's `.by` modules as the program does, then runs the `sitecustomize` the environment
# has, which this one displaced
import os
import sys


class _Native:
    """The calls of the interpreter's own that by's code makes, taken as this loads, before the
    program runs. A program can put its own in `os` and `_thread`, as gevent's and eventlet's
    monkey patching do, which close a descriptor once a loop of theirs runs, or start a greenlet in
    place of a thread: by's code waits on neither, and would never be woken."""

    def __init__(self):
        import _thread

        native = __import__("nt" if os.name == "nt" else "posix")
        for name in (
            "close",
            "execv",
            "fstat",
            "get_inheritable",
            "kill",
            "listdir",
            "lstat",
            "open",
            "pipe",
            "posix_spawn",
            "putenv",
            "read",
            "set_inheritable",
            "stat",
            "sysconf",
            "unsetenv",
            "waitpid",
            "waitstatus_to_exitcode",
            "POSIX_SPAWN_CLOSE",
            "POSIX_SPAWN_CLOSEFROM",
            "POSIX_SPAWN_DUP2",
            "POSIX_SPAWN_OPEN",
        ):
            if hasattr(native, name):
                setattr(self, name, getattr(native, name))
        self.start_new_thread = _thread.start_new_thread
        self.allocate_lock = _thread.allocate_lock


native = _Native()

# the python the run's modules were transpiled for. a python older than it cannot run them, and
# gets no import support
_MIN_VERSION = ()
_BOOT = os.path.dirname(os.path.abspath(__file__))
_RUN = os.path.dirname(_BOOT)
# the descriptor of the run directory's lock once this python holds it, with the device and inode
# of the file it was opened on, which it holds until it ends or closes the descriptor
_HELD = None
_BOOTED = False
# the installation's directories, where by's own code imports from (see `installed`)
INSTALLATION = None


def _real(path):
    return os.path.normcase(os.path.realpath(path or os.curdir))


def python_path():
    """The entries of the PYTHONPATH as python puts them on `sys.path`: absolute, an empty one the
    working directory, and each once. None where python reads no PYTHONPATH, or it is empty."""
    given = "" if sys.flags.ignore_environment else os.environ.get("PYTHONPATH", "")
    entries = []
    spelled = set()
    for entry in given.split(os.pathsep) if given else []:
        entry = os.path.abspath(entry)
        if os.path.normcase(entry) not in spelled:
            spelled.add(os.path.normcase(entry))
            entries.append(entry)
    return entries


def _standard_library():
    # where python has its own `os`, which it imports as it starts, and where it looks for the
    # library's extension modules, whatever `sys.path` holds
    source = os.path.dirname(os.__file__)
    if os.name == "nt":
        return [source, os.path.join(sys.base_exec_prefix, "DLLs")]
    version = os.path.basename(source)
    return [
        source,
        os.path.join(sys.base_exec_prefix, getattr(sys, "platlibdir", "lib"), version, "lib-dynload"),
    ]


def _site_packages():
    # none under `-S`, with which python imports no `site`
    site = sys.modules.get("site")
    if site is None:
        return []
    directories = list(site.getsitepackages())
    if site.ENABLE_USER_SITE:
        directories.append(site.getusersitepackages())
    return directories


def installation(given):
    """The directories of the installation, the standard library's first: those python says it has,
    and what `sys.path` holds after the standard library's, where python and its `site` put the
    installed packages, but for the entries `given`, which the program is given."""
    library = _standard_library()
    told = set(_real(entry) for entry in library)
    packages = set(_real(entry) for entry in _site_packages())
    given = set(_real(entry) for entry in given)
    directories = dict((_real(entry), entry) for entry in library)
    reached = False
    for entry in sys.path:
        real = _real(entry)
        if real in told:
            reached = True
            # as python spells it, which is what python's finder of it is kept by
            directories[real] = entry
        elif real in packages or reached and real not in given:
            directories.setdefault(real, entry)
    return list(directories.values())


def installed():
    """The directories of the installation, as they were when by's code first asked: a program, a
    `sitecustomize` or a debugger changes `sys.path` as it likes."""
    global INSTALLATION
    if INSTALLATION is None:
        INSTALLATION = installation(python_path())
    return INSTALLATION


def privately_found(*names, within=None):
    """The standard library's modules `names`, for by's own code alone: imported from the
    installation's directories, and left out of `sys.modules` with every module they
    imported, so the program imports each of them as it would were there no `by`, as the project's
    own module where the checker reads one of that name. Each is one that holds none of the
    process's state, which a second copy is no different from the first in, and `None` for one the
    installation has none of. Asked before the program runs, when every module `sys.modules` holds
    is one python imported as it started, or the interpreter's own.

    `within`, given, is called with the modules while they are still imported, when all of them
    are found, and what it returns stands in their place: what it does may import more of them,
    which imported later would be another copy that knows nothing of these."""
    saved = sys.path[:]
    before = set(sys.modules)
    sys.path[:] = installed()
    modules = []
    try:
        for name in names:
            try:
                __import__(name)
            except ImportError:
                modules.append(None)
            else:
                modules.append(sys.modules[name])
        if within is not None and None not in modules:
            modules = within(*modules)
    finally:
        sys.path[:] = saved
        for name in set(sys.modules) - before:
            del sys.modules[name]
    return tuple(modules)


def privately(*names, within=None):
    """`privately_found`, of modules by's code cannot do without."""
    modules = privately_found(*names, within=within)
    missing = [name for name, module in zip(names, modules) if module is None]
    if missing:
        raise ImportError(
            "by runs a program with " + ", ".join(missing) + " of the standard library, which is in "
            "none of the installation's directories: " + os.pathsep.join(installed())
        )
    return modules


# the modules the lock is taken with, imported by the first `hold()`, which is before the program
# runs: imported later, `privately` would change the `sys.path` and `sys.modules` the program is
# using
_LOCKING = None


def _locking():
    global _LOCKING
    if _LOCKING is None:
        if os.name == "nt":
            _LOCKING = privately("_ctypes", within=_lock_file_ex)
        else:
            _LOCKING = privately("fcntl")
    return _LOCKING


def _lock_file_ex(_ctypes):
    # `LockFileEx`, bound through `_ctypes` alone: `ctypes` imports `sysconfig`, and with it
    # `threading` and `warnings`, whose private copies would be second copies of the process's state
    class Pointer(_ctypes._SimpleCData):
        _type_ = "P"

    class Dword(_ctypes._SimpleCData):
        _type_ = "L"

    class Bool(_ctypes._SimpleCData):
        _type_ = "i"

    class Quad(_ctypes._SimpleCData):
        _type_ = "Q"

    # an `OVERLAPPED`, two pointer-sized integers, two `DWORD`s and a handle, all zero for a lock
    # from the start of the file, held in quads so that it is aligned at least as its members are
    class Overlapped(_ctypes.Array):
        _type_ = Quad
        _length_ = -(-(3 * _ctypes.sizeof(Pointer) + 2 * _ctypes.sizeof(Dword)) // 8)

    class Kernel32:
        _handle = _ctypes.LoadLibrary("kernel32")

    class WinApi(_ctypes.CFuncPtr):
        _flags_ = _ctypes.FUNCFLAG_STDCALL | _ctypes.FUNCFLAG_USE_LASTERROR
        _restype_ = Bool

    lock_file = WinApi(("LockFileEx", Kernel32))
    lock_file.argtypes = [Pointer, Dword, Dword, Dword, Dword, Pointer]
    return _ctypes, lock_file, Overlapped


def _lock_shared(fd):
    # the lock `by` takes on the file, which is `flock`'s, and `LockFileEx`'s over the whole file
    # on windows, where python has no call for one that is shared
    if os.name != "nt":
        (fcntl,) = _locking()
        fcntl.flock(fd, fcntl.LOCK_SH)
        return
    import msvcrt

    _ctypes, lock_file, Overlapped = _locking()
    if not lock_file(
        msvcrt.get_osfhandle(fd), 0, 0, 0xFFFFFFFF, 0xFFFFFFFF, _ctypes.byref(Overlapped())
    ):
        code = _ctypes.get_last_error()
        raise OSError(None, _ctypes.FormatError(code).strip(), None, code)


def _still_held():
    # whether the descriptor the lock was taken through is still open on the lock file: a python
    # can close it, as a daemon closing every descriptor it inherited does, and open another file
    # on the number it had
    try:
        found = native.fstat(_HELD[0])
    except OSError:
        return False
    return (found.st_dev, found.st_ino) == _HELD[1]


def hold():
    """Hold the lock on the run directory this is in for as long as this python lives, so the
    run cache keeps it, and say whether it is still there: the cache removes a run directory only
    while it holds the lock itself, and a python that takes it after that finds it gone. A python
    the program started can outlive the program and the `by` that ran it, and holds it itself.

    Asked again, it takes the lock again when this python closed the descriptor it held it
    through. One that runs this python again in its place hands that one the descriptor (see
    `execv`), and no other process inherits it."""
    global _HELD
    if _HELD is not None:
        if _still_held():
            return True
        _HELD = None
    _locking()
    project = os.path.dirname(os.path.dirname(_RUN))
    lock = os.path.join(project, "locks", os.path.basename(_RUN))
    fd = _handed(lock)
    if fd is None:
        try:
            fd = native.open(lock, os.O_RDONLY | os.O_CREAT, 0o666)
        except OSError:
            return False
        try:
            _lock_shared(fd)
        except OSError:
            native.close(fd)
            return False
    try:
        opened = native.fstat(fd)
    except OSError:
        native.close(fd)
        return False
    if not os.path.isfile(os.path.join(_RUN, "_by_runner.py")):
        native.close(fd)
        return False
    _HELD = (fd, (opened.st_dev, opened.st_ino))
    _wrap_execv()
    return True


# the environment variable through which a python hands the python it runs again in its place the
# descriptor it holds the run directory's lock through, as `<descriptor>:<device>:<inode>`
_HANDED = "_BY_RUN_LOCK"


def _handed(lock):
    # the descriptor of the lock file at `lock` that the python this one replaced handed it, which
    # holds the lock already, or `None`. what it handed is this python's alone, and none of the
    # processes this one starts sees it
    handed = os.environ.pop(_HANDED, None)
    if not handed:
        return None
    try:
        fd, device, inode = (int(part) for part in handed.split(":"))
        found = native.fstat(fd)
        expected = native.stat(lock)
    except (ValueError, OSError):
        return None
    if (found.st_dev, found.st_ino) != (device, inode) or (
        expected.st_dev,
        expected.st_ino,
    ) != (device, inode):
        return None
    native.set_inheritable(fd, False)
    return fd


_WRAPPED = False


def _wrap_execv():
    # `os.execv`, through which every `os.exec*` that is given no environment runs a program in
    # this python's place, as `os` spells each of them on every python by supports
    global _WRAPPED
    if not _WRAPPED and os.name != "nt":
        _WRAPPED = True
        os.execv = execv


def execv(*args, **keywords):
    """Hand the descriptor this python holds the run directory through to this python run again in
    its place, so it holds the run directory from the moment this one ends: the descriptor is
    inheritable across that exec alone, and the python takes it over, where one it opened anew
    would be a second, and a gap before it took the lock would let the cache collect the run
    directory.

    The program run in its place is this python when the exec runs this interpreter with the
    environment this process has, as `os.execv` and every `os.exec*` given no environment do, with
    nothing in its command line or its environment that keeps it from importing the run's `boot`
    (see `_imports_boot`). Any other program, or an environment the program gave an exec, which
    nothing is added to, gets nothing: a python of the program started so takes the lock itself,
    as one it starts as a process of its own does. An exec that fails takes the descriptor back.

    It stands for `os.execv` as the interpreter has it: its signature, read through `__wrapped__`,
    its name, which pickles as `os.execv`, a call it would refuse refused by it, and its errors.
    On windows, an exec is a new process, and the lock the process that started it took is
    released as it ends, whatever handles it passed on, so nothing is handed over there, and
    `os.execv` is left as it is."""
    if keywords or len(args) != 2:
        return native.execv(*args, **keywords)
    path, argv = args
    handed = _handing(path, argv)
    try:
        return native.execv(path, argv)
    finally:
        if handed:
            native.unsetenv(_HANDED)
            if _still_held():
                native.set_inheritable(_HELD[0], False)


execv.__wrapped__ = native.execv
execv.__module__ = "os"
execv.__name__ = execv.__qualname__ = "execv"


def _handing(path, argv):
    # whether the exec of `path` with `argv` is handed the descriptor, which it then is
    try:
        if (
            _HELD is None
            or not _still_held()
            or isinstance(path, int)
            or not sys.executable
            or not os.path.samefile(path, sys.executable)
            or not _imports_boot(argv)
        ):
            return False
        fd, (device, inode) = _HELD
        native.putenv(_HANDED, "%d:%d:%d" % (fd, device, inode))
        native.set_inheritable(fd, True)
        return True
    except (OSError, TypeError, ValueError):
        return False


def _imports_boot(argv):
    """Whether python started with the arguments `argv`, `argv[0]` its name, and this process's
    environment imports the `sitecustomize` of this run's `boot`, as python reads its command line:
    the options before what it runs, a script, `-c`, `-m` or `-`, in which `-E` and `-I` have it
    ignore the `PYTHONPATH` that names `boot`, and `-S` keeps it from running `site`, which imports
    a `sitecustomize`."""
    python_path = os.environ.get("PYTHONPATH")
    entries = python_path.split(os.pathsep) if python_path else []
    if os.path.realpath(_BOOT) not in [os.path.realpath(entry or os.curdir) for entry in entries]:
        return False
    arguments = [os.fsdecode(argument) for argument in list(argv)[1:]]
    index = 0
    while index < len(arguments):
        argument = arguments[index]
        index += 1
        if argument == "--" or argument == "-" or not argument.startswith("-"):
            return True
        if argument.startswith("--"):
            # the one long option that takes a value takes the next argument when it holds none
            if argument == "--check-hash-based-pycs":
                index += 1
            continue
        for position, option in enumerate(argument[1:], 1):
            if option in ("E", "I", "S"):
                return False
            if option in ("c", "m"):
                return True
            if option in ("W", "X"):
                # its value, the rest of this argument, or the next
                if position == len(argument) - 1:
                    index += 1
                break
    return True


def _load(name, path):
    # through python's import system itself, which every python has imported as it starts, and
    # which imports nothing a program could import another copy of
    import _frozen_importlib
    import _frozen_importlib_external

    spec = _frozen_importlib_external.spec_from_file_location(name, path)
    module = _frozen_importlib.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def _install():
    if not hold():
        sys.stderr.write(
            "note: the run cache no longer holds " + _RUN + ", which this python was started "
            "to run a program out of, so it imports none of the program's `.by` modules\n"
        )
        return
    # the runner imports the two by name, which python would look for on `sys.path`
    _load("_by_project", os.path.join(_RUN, "_by_project.py"))
    _load("_by_sourcemap", os.path.join(_RUN, "_by_sourcemap.py"))
    _load("_by_runner", os.path.join(_RUN, "_by_runner.py")).install_in_child()


def _after_boot():
    # the entries of `sys.path` after this directory, as python's `site` made them, before the
    # import support puts the project's module roots among them
    here = os.path.realpath(_BOOT)
    real = [os.path.realpath(entry or os.curdir) for entry in sys.path]
    return sys.path[real.index(here) + 1 :] if here in real else []


def _chain(after):
    # the next `sitecustomize` on `sys.path` after this directory, `after`. one ahead of it would
    # have been imported in place of this one, and has run already. then the first
    # `usercustomize` of them, which python's `site` imports after the `sitecustomize` where the
    # user's site directory is enabled, and which it found none of where it is a module root's,
    # the module roots not being on `sys.path` yet
    import _frozen_importlib
    import _frozen_importlib_external

    for name in ("sitecustomize", "usercustomize"):
        if name == "usercustomize" and (
            name in sys.modules or not getattr(sys.modules.get("site"), "ENABLE_USER_SITE", False)
        ):
            continue
        spec = _frozen_importlib_external.PathFinder.find_spec(name, after)
        if spec is None or spec.loader is None:
            continue
        module = _frozen_importlib.module_from_spec(spec)
        # what `import sitecustomize` gives from here on, as it would without this one
        sys.modules[name] = module
        spec.loader.exec_module(module)


# set in the environment of the program's own python, which `by run` starts on its runner with this
# directory at the head of its PYTHONPATH: the runner gives it the import support, and then runs the
# next `sitecustomize` on its `sys.path` as this does in a python the program starts
RUNNER = "_BY_RUNNER"


def chain(after):
    """Run the first `sitecustomize` of the directories `after`, and the first `usercustomize` where
    python's `site` imports one, as python's `site` would have run them in place of this one."""
    _chain(after)


def boot():
    """What the run's `sitecustomize` does, once in a python."""
    global _BOOTED
    if _BOOTED:
        return
    _BOOTED = True
    if os.environ.get(RUNNER) is not None:
        return
    after = _after_boot()
    try:
        if sys.version_info[:2] >= _MIN_VERSION:
            _install()
    finally:
        _chain(after)
"#;

/// the line [`BY_RUNNER_SRC`] holds for the runtime's definitions, which [`runner_source`] fills in
const RUNTIME_LINES_PLACEHOLDER: &str = "_RUNTIME_LINES = {}\n";

/// the line [`BY_RUNNER_SRC`] holds for the files of by's own python in the run directory, which
/// [`runner_source`] fills in
const MACHINERY_FILES_PLACEHOLDER: &str = "_MACHINERY_FILES = []\n";

/// the line [`BY_RUNNER_SRC`] holds for the distributions of by's own in the run directory, which
/// [`runner_source`] fills in
const OWN_DISTRIBUTIONS_PLACEHOLDER: &str = "_OWN_DISTRIBUTIONS = []\n";

/// the line [`BY_RUNNER_SRC`] holds for the python that unpacks a module's entry of the map,
/// which [`runner_source`] fills in
const UNPACK_PLACEHOLDER: &str = "# the unpacking of the map's entries\n";

/// the python `by` writes into the run directory to run the program, none of which is the
/// program's: what a traceback and a profile leave out
const MACHINERY_FILES: [&str; 8] = [
    BY_RUNNER_FILENAME,
    BY_REPL_FILENAME,
    BY_PYTEST_PLUGIN_FILENAME,
    BY_DJANGO_FILENAME,
    BY_TEAMCITY_FILENAME,
    BY_COVERAGE_PLUGIN_FILENAME,
    BY_COLLECT_FILENAME,
    BY_BOOT_PATH,
];

/// the runner shim, with the line of `_by_runtime.py` each of the runtime's definitions starts
/// on, by the names it binds — what a profile names the runtime's code by — the files of
/// by's own python beside it, and the unpacking of the map's entries
fn runner_source() -> anyhow::Result<String> {
    anyhow::ensure!(
        BY_RUNNER_SRC.contains(RUNTIME_LINES_PLACEHOLDER),
        "the runner has no place for the runtime's lines"
    );
    anyhow::ensure!(
        BY_RUNNER_SRC.contains(MACHINERY_FILES_PLACEHOLDER),
        "the runner has no place for the files of by's own python"
    );
    anyhow::ensure!(
        BY_RUNNER_SRC.contains(OWN_DISTRIBUTIONS_PLACEHOLDER),
        "the runner has no place for the distributions of by's own"
    );
    anyhow::ensure!(
        BY_RUNNER_SRC.contains(UNPACK_PLACEHOLDER),
        "the runner has no place for the unpacking of the map's entries"
    );
    // a json object of strings and integers is a python dict literal, and a json array of
    // strings a python list literal
    let lines = serde_json::to_string(&by_transforms::runtime::definition_lines())?;
    let machinery = serde_json::to_string(&MACHINERY_FILES)?;
    let distributions = serde_json::to_string(&[BY_PYTEST_DISTRIBUTION_DIR])?;
    Ok(BY_RUNNER_SRC
        .replacen(
            RUNTIME_LINES_PLACEHOLDER,
            &format!("_RUNTIME_LINES = {lines}\n"),
            1,
        )
        .replacen(
            MACHINERY_FILES_PLACEHOLDER,
            &format!("_MACHINERY_FILES = {machinery}\n"),
            1,
        )
        .replacen(
            OWN_DISTRIBUTIONS_PLACEHOLDER,
            &format!("_OWN_DISTRIBUTIONS = {distributions}\n"),
            1,
        )
        .replacen(
            UNPACK_PLACEHOLDER,
            &format!("{}\n\n", by_stage::sourcemap::UNPACK_SRC),
            1,
        ))
}

const BY_RUNNER_SRC: &str = r#"# generated by `by run` — runs the target module with .by-aware tracebacks
# the names the interpreter puts in a script's namespace before the script runs, read from this
# file's, which is one, before anything here binds a name. the program's `__main__` is given them
_SCRIPT_NAMES = frozenset(globals())

# every python a program starts imports this as it starts, and the program imports a module of
# the standard library's as it would were there no runner: as the project's own where the checker
# reads one of that name. so the runner imports nothing into `sys.modules` but the modules every
# python has imported as it starts, and the interpreter's own, which no file on `sys.path` can
# stand in for. `warnings`, through which python reports what compiling a module warns of, which
# the runner moves to the `.by`, it imports as the first module is compiled, and not where the
# project has a module of that name (see `_by_code`). what else it needs it imports privately (see
# `_privately`), or where it is needed, from the installation
import _frozen_importlib as _bootstrap
import _frozen_importlib_external as _bootstrap_external
import atexit
import builtins
import marshal
import os
import stat
import sys


def _on_installation(call):
    """What `call()` answers with `sys.path` holding only the installation's directories, the
    standard library's and the environment's installed packages: what it imports is found there
    rather than in a directory of the project's, which the checker reads a module of that name in."""
    saved = sys.path[:]
    sys.path[:] = _BOOT.installed()
    try:
        return call()
    finally:
        sys.path[:] = saved


def _privately(*names):
    # see `_by_boot.privately`
    return _BOOT.privately(*names)


# run as a script, this is the module `_by_runner` all the same, which every python the program
# starts imports it as: what it defines is named after that module, and found in it, whatever the
# program's `__main__` becomes, so a spec of one of the program's modules pickles in one python and
# unpickles in another. it has the spec and the loader importing it gives it, as python reads the
# source of a module's frame in a traceback through them, and warns of a module other than
# `__main__` without a spec, from python 3.15 on
_RUN_AS_SCRIPT = __name__ == "__main__"
if _RUN_AS_SCRIPT:
    __name__ = "_by_runner"
    __spec__ = _bootstrap_external.spec_from_file_location(__name__, __file__)
    __loader__ = __spec__.loader
    sys.modules["_by_runner"] = sys.modules["__main__"]


def _hold_run_directory():
    # the run directory's lock, held by every python running a program out of the run directory,
    # this one among them, before anything else is read out of it. `_by_boot` takes it, which a
    # python the program starts has imported already
    boot = sys.modules.get("_by_boot")
    if boot is None:
        path = os.path.join(os.path.dirname(os.path.realpath(__file__)), "boot", "_by_boot.py")
        spec = _bootstrap_external.spec_from_file_location("_by_boot", path)
        boot = _bootstrap.module_from_spec(spec)
        spec.loader.exec_module(boot)
        sys.modules["_by_boot"] = boot
    if not boot.hold():
        sys.stderr.write(
            f"by: the run cache no longer holds {boot._RUN}, which the program runs out of\n"
        )
        sys.exit(2)
    return boot


# `_by_boot`, which holds the run directory for this python
_BOOT = _hold_run_directory()

# the two modules of the run directory the runner reads, which a python the program starts has
# loaded already, and the program's own finds on `sys.path` only while python puts the run
# directory at its head, as it does not under `-P` or `PYTHONSAFEPATH`
for _name in ("_by_project", "_by_sourcemap"):
    if _name not in sys.modules:
        _BOOT._load(_name, os.path.join(_BOOT._RUN, _name + ".py"))

# what the import support uses as it answers an import, which every python of the program imports
# as it starts: three leaves, each of which imports none but the interpreter's own modules, so
# that what a child of the program costs to start is its own. a sha-256 is openssl's, as `hashlib`
# makes it, and python's own on an installation without openssl
(_OPCODE,) = _privately("opcode")
(_JSON,) = _BOOT.privately_found("_json")


def _sha256_maker():
    for name, maker in (("_hashlib", "openssl_sha256"), ("_sha2", "sha256"), ("_sha256", "sha256")):
        (module,) = _BOOT.privately_found(name)
        if hasattr(module, maker):
            return getattr(module, maker)
    return None


_SHA256 = _sha256_maker()


from _by_project import (
    BUILD_MANIFEST, BY, DIRECTORIES, EXTENSIONS, EXTRA_PATHS, LEFT_OUT, MODULES, PACKAGES, ROOT,
    ROOTS, RUNTIME_PACKAGES, TOP_LEVEL, UNCOMPILABLE,
)
from _by_sourcemap import BY_CODE, COLUMNS, DIGESTS, FUNCTIONS, SOURCEMAP

# what looking a module up and reading the files the map describes use, bound as the runner is
# loaded: a test reporter reads them while a test's patches are in place, as
# `monkeypatch.setattr(builtins, "open", ...)` makes one
_realpath, _join_path = os.path.realpath, os.path.join
_dirname, _basename, _isfile = os.path.dirname, os.path.basename, os.path.isfile
_stat, _open = os.stat, builtins.open

# index the sourcemap by realpath so symlinked temp dirs (e.g. /tmp on macOS)
# still match the filenames python reports in frames. the key the entry was
# written under travels with it, because DIGESTS is keyed the unresolved way
_BY_MAP = {_realpath(py): (py, info) for py, info in SOURCEMAP.items()}


def _by_key(path):
    """`path`, a `.by` or a directory of the project, as the runner looks it up: its directory's
    links resolved, and not its own. a `.by` that is a link to another is a module of its own, as
    a `.py` that is one is to python, found by its own name, and named by it."""
    return _join_path(_real_directory(_dirname(path)), _basename(path))


# each directory `_real_directory` resolved, by the path it was asked for: a module looked up reads
# its directory's links once, rather than once a component for each file asked of the directory.
# `importlib.invalidate_caches()` forgets them, as it has python's finder forget what it read
_REAL_DIRECTORIES = {}


def _real_directory(directory):
    real = _REAL_DIRECTORIES.get(directory)
    if real is None:
        real = _REAL_DIRECTORIES[directory] = _realpath(directory)
    return real


# the .by files themselves, which a module compiled by `_by_code` names in its frames,
# with the key of the entry each was transpiled under
_BY_SOURCES = {_by_key(info[0]): py for py, info in SOURCEMAP.items()}


# the unpacking of the map's entries
# each entry's line table, by its key, unpacked the first time a location in its module is
# asked about. the map packs it into one string: it is imported fresh by every run, and
# compiling a literal list for every line of a large project took longer than the program
_LINE_TABLES = {}


def _line_table(key):
    lines = _LINE_TABLES.get(key)
    if lines is None:
        lines = _LINE_TABLES[key] = _unpack_lines(SOURCEMAP[key][1])
    return lines


# each entry's functions the transpiler wrote or renamed, by its key, unpacked the first time a
# frame of its module is asked what its function stands for
_FUNCTION_TABLES = {}


def generated_functions(path):
    """Each function the transpile of the `.by` module of the program at `path` defines that the
    transpiler wrote or renamed, as the map's `FUNCTIONS` tells it (see `_unpack_functions`), by
    the zero-based line and byte column of the transpile its `def`, `async` or `lambda` keyword
    is at. `None` for a path that is no `.by` module, and for a module the map tells none of,
    as of one transpiled again since the run started."""
    key = transpile_of(path)
    if key is None:
        return None
    functions = _FUNCTION_TABLES.get(key)
    if functions is None:
        packed = FUNCTIONS.get(key)
        if packed is None:
            return None
        functions = _FUNCTION_TABLES[key] = _unpack_functions(packed, len(_line_table(key)))
    return functions


# the line of `_by_runtime.py`, as `by` writes it, each of the runtime's definitions starts
# on, by the names it binds. `by run` fills it in
_RUNTIME_LINES = {}
# what a profile names the runtime's code by, which is no file: `<frozen runpy>` is python's
# own name for code it holds rather than reads
_RUNTIME_FILE = "<by runtime>"
# while the program is profiled, each code object `_relined` gave no `.by` line, by its id,
# with the transpile and the line of it it was compiled from
_TRANSPILER_WRITTEN = None
# the profiler measuring the program, once the program's first line has run
_PROFILER = None
# while the program is profiled, the modules the profile is measured and written with
_PROFILING = None

# this file, whose frames are never the program's
_RUNNER = os.path.realpath(__file__)
# the files python names the frames of its import machinery by
_IMPORT_MACHINERY = frozenset(("<frozen importlib._bootstrap>", "<frozen importlib._bootstrap_external>"))
# the start of the name `by repl` compiles an input under, `<by-input-3>`
_SESSION_INPUT = "<by-input-"
# the run's directory in the run cache, which this file is at the top of
_RUN_DIR = os.path.dirname(_RUNNER)
# the names of the files of by's own python at the top of the run directory, this one among them.
# `by run` fills it in
_MACHINERY_FILES = []
# those files, whose frames run the program and are never its own: a traceback and a profile
# leave them out
_MACHINERY = {os.path.realpath(os.path.join(_RUN_DIR, name)) for name in _MACHINERY_FILES}
# by's own modules at the top of the run directory, by the names the runtime's users, a plugin
# and the runner import them as. `_ByFinder` finds them whatever `sys.path` holds, which never
# holds the run directory
_OWN_MODULES = {
    os.path.splitext(os.path.basename(path))[0]: path
    for path in map(os.path.realpath, BY_CODE)
    if os.path.dirname(path) == _RUN_DIR
}
# the directories of the distributions of by's own at the top of the run directory, which
# `_ByFinder` finds likewise. `by run` fills it in
_OWN_DISTRIBUTIONS = []
# the project's root, as the frames of its hand-written modules name it
_ROOT = os.path.realpath(ROOT)
# the directories the checker reads as packages without an initializer
_BY_PACKAGES = set(map(_by_key, PACKAGES))
# every project directory a build lays out, the project root among them: a directory that is none
# of these is one the build leaves out, which is no package of the program, but for a directory
# made since the run started, which `by` answers the build would lay out (see `_laid_out_directory`)
_LAID_OUT = set(map(os.path.realpath, DIRECTORIES))
# every project file the build lays out as a module: a file in a laid out directory that is none of
# these is one the build leaves out, which the program cannot import, but for a file added since
# the run started, which `by` answers the build would lay out
_MODULES = set(map(_by_key, MODULES))
# what each of those directories holds that the build leaves out: the files named as modules, and the
# directories that hold one
_LEFT_OUT = set(map(_by_key, LEFT_OUT))
# the project directories a build writes its copy of the runtime in, whose `_by_runtime` the
# program run in place imports as the one beside the runner
_RUNTIME_PACKAGES = frozenset(map(os.path.realpath, RUNTIME_PACKAGES))
_RUNTIME_MODULE = "_by_runtime"
# each `.by` module `by run --compiled` built an extension of, with the name it was built for,
# the extension and the digest of the `.by` it was built from
_BY_EXTENSIONS = {_by_key(by_path): built for by_path, built in EXTENSIONS.items()}
# each module of the program python cannot compile, with the digest of what it held and the error
# importing it raises: one the run could not transpile, which `by collect-tests` runs a program
# without, and one saved since the run started with a source that does not parse, which `by`
# answered so of
_UNCOMPILABLE = {_by_key(by_path): error for by_path, error in UNCOMPILABLE.items()}

# entries a check has found no longer the files they were transpiled from. a `.by` can be
# saved over at any moment of a run, so one that matched is checked again before a module
# is compiled, and before a traceback names a line of it
_STALE = set()
# what `_by_lines` answered for each entry the first time it matched, by its key: the
# widths it read are those of the two files the digests matched, which describe that
# transpile for as long as the run lasts
_LINES = {}


def _digest_matches(path, spec):
    # the algorithm is named in the value, so one this reader does not know is a
    # refusal rather than hex it could never have produced
    algorithm, _, expected = spec.partition(":")
    if algorithm != "sha256" or _SHA256 is None:
        return False
    digest = _SHA256()
    try:
        with _open(path, "rb") as handle:
            for chunk in iter(lambda: handle.read(65536), b""):
                digest.update(chunk)
    except OSError:
        return False
    return digest.hexdigest() == expected


def _stale(key, by_path):
    _STALE.add(key)
    if not _isfile(key):
        sys.stderr.write(
            f"note: the run cache no longer holds the transpile of {by_path}, "
            "so no frame names a line of it\n"
        )
        return
    sys.stderr.write(
        f"note: {by_path} no longer matches what it was transpiled from, "
        "so no frame names a line of it\n"
    )


def _is_current(key, by_path, checked=None):
    # the map describes a *pair* of files, and a .by line read out of it is only
    # true while both are still the ones it was built from. a source saved since
    # the transpile would otherwise be quoted at line numbers belonging to the
    # file it replaced — a wrong answer, where leaving the frame generated is
    # merely a worse one. `checked` holds what one answer, a traceback of many
    # frames, has found already
    if key in _STALE:
        return False
    if checked is not None and key in checked:
        return checked[key]
    digests = DIGESTS.get(key)
    current = (
        digests is not None
        and _digest_matches(by_path, digests["by"])
        and _digest_matches(key, digests["py"])
    )
    if not current:
        _stale(key, by_path)
    if checked is not None:
        checked[key] = current
    return current


def _still_current(key, by_path, checked):
    # a module `_by_code` compiled has its `.by` lines in its frames already, checked
    # when it was loaded. a `.by` saved over since then no longer has those lines, so
    # it is checked again before a frame names one
    if key in _STALE:
        return False
    if key in checked:
        return checked[key]
    digests = DIGESTS.get(key)
    current = digests is not None and _digest_matches(by_path, digests["by"])
    if not current:
        _stale(key, by_path)
    checked[key] = current
    return current


def _is_project_file(filename):
    # a hand-written `.py` of the project. none of by's own files is one, and neither is code
    # python names by no path, `<frozen importlib._bootstrap>`, which a relative path would read
    # as a file in the working directory
    if not os.path.isabs(filename):
        return False
    real = os.path.realpath(filename)
    return real.startswith(_ROOT + os.sep) and real not in _MACHINERY


def _program_frames(filenames):
    """Which of the frames named `filenames`, a traceback's from the outermost in, are the
    program's, by their indices: none of those that ran before its first, which by's own started,
    none of by's own, and none of python's import machinery that called by's loader."""
    # an input to a `by repl` session is the program's own as much as a module of the project is
    first = next(
        (
            index
            for index, filename in enumerate(filenames)
            if os.path.realpath(filename) in _BY_MAP
            or _by_key(filename) in _BY_SOURCES
            or _is_project_file(filename)
            or filename.startswith(_SESSION_INPUT)
        ),
        0,
    )
    kept = list(range(first, len(filenames)))
    # python leaves out of a traceback the frames of its import machinery that called its loader's
    # compile of a module, as it leaves out those that ran the module: a module of the program that
    # cannot be compiled, as one whose source does not parse, raised out of by's loader, is
    # reported as python reports a `.py` that cannot be, by the import that asked for it
    loading = len(kept)
    while loading > 0 and os.path.realpath(filenames[kept[loading - 1]]) in _MACHINERY:
        loading -= 1
    importing = loading
    while importing > 0 and filenames[kept[importing - 1]] in _IMPORT_MACHINERY:
        importing -= 1
    kept = kept[:importing] + kept[loading:]
    # by's own frames are never the program's, whether or not one of the program's was told
    # apart above, as a hand-written `.py` run as `__main__` is not: above the program's frames
    # they are what started it, and below, what it called without knowing it, the loader the
    # runner puts on each `.by` module and the standard input `by repl` reads its lines through
    return [index for index in kept if os.path.realpath(filenames[index]) not in _MACHINERY]


def _rewrite(frames, checked):
    frames = [frames[index] for index in _program_frames([f.filename for f in frames])]
    out = []
    for f in frames:
        compiled_from = _BY_SOURCES.get(_by_key(f.filename))
        if compiled_from is not None and not _still_current(compiled_from, f.filename, checked):
            # its line is one of the file that was transpiled, which is gone. the
            # generated line it came from is named instead when it is the only one
            # that `.by` line was written as, and no line at all when it is not
            generated = _line_table(compiled_from)
            written_as = [
                index + 1
                for index, line in enumerate(generated)
                if f.lineno and line == f.lineno - 1
            ]
            if len(written_as) == 1:
                out.append(_traceback().FrameSummary(compiled_from, written_as[0], f.name))
            else:
                out.append(f'  File "{f.filename}", in {f.name}\n')
            continue
        entry = _BY_MAP.get(os.path.realpath(f.filename))
        if entry is not None and f.lineno is not None:
            key, (by_path, _) = entry
            lines = _line_table(key)
            idx = f.lineno - 1
            mapped = lines[idx] if 0 <= idx < len(lines) else None
            if mapped is not None and _is_current(key, by_path, checked):
                by_lineno = mapped + 1
                text = _source_line(by_path, by_lineno).strip() or f.line
                out.append(_traceback().FrameSummary(by_path, by_lineno, f.name, line=text))
                continue
        out.append(f)
    return out


def _traceback():
    """`traceback`, which the runner formats an error with once it reports one: the module the
    program imports under that name, imported as python's own excepthook imports it from python
    3.13 on, which a thread of the program's can be running beside."""
    return __import__("traceback")


def _program_stack_type():
    """The frames of one exception of a traceback, as `_rewrite` leaves them, which
    `traceback.TracebackException` formats in place of the frames it extracted."""
    traceback = _traceback()

    class _ProgramStack(traceback.StackSummary):
        def format(self, **kwargs):
            # a frame `_rewrite` could only name is already text. the others are formatted a
            # run at a time, so python still folds a repeated one
            out = []
            run = []
            for frame in [*self, None]:
                if isinstance(frame, traceback.FrameSummary):
                    run.append(frame)
                    continue
                out.extend(traceback.StackSummary.from_list(run).format(**kwargs))
                run = []
                if frame is not None:
                    out.append(frame)
            return out

    return _ProgramStack


def _source_line(path, line):
    # the text of the 1-based `line` of the source at `path`, read as python reads a module's, or
    # nothing for a line it has none of
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            for number, text in enumerate(handle, 1):
                if number == line:
                    return text
    except OSError:
        pass
    return ""


def _program_stack(stack, evalue, checked):
    traceback = _traceback()
    program_stack = _program_stack_type()
    frames = _rewrite(stack, checked)
    if (
        isinstance(evalue, SyntaxError)
        and evalue.filename is not None
        and (
            _by_key(evalue.filename) in _BY_SOURCES or _by_key(evalue.filename) in _UNCOMPILABLE
        )
        and all(
            isinstance(frame, traceback.FrameSummary)
            and os.path.realpath(frame.filename) == _RUNNER
            for frame in frames
        )
    ):
        # the program's own module, which the runner could not compile: every frame
        # is the runner's, so it is reported as python reports a script it cannot
        # compile, by where the error is and nothing above it
        return program_stack()
    return program_stack(frames)


def format_exception(etype, evalue, tb):
    """The traceback python prints for an exception, with every frame of a module's
    transpile at the line of the `.by` it stands for, and none of the frames that
    ran before the program's first.

    It is python's own `traceback.TracebackException`, so what python prints around
    the frames is printed here too: the exceptions chained to this one, its cause or
    the one it was raised while handling, an exception group's exceptions, and notes.
    Only the frames of each are replaced."""
    report = _traceback().TracebackException(etype, evalue, tb)
    # whether each entry its frames name still matches, which is checked once for all of them
    checked = {}
    # each exception python will report, beside the one it was extracted from. python
    # leaves out of the chain one it has already reported, so this ends
    pending = [(report, evalue)]
    while pending:
        node, value = pending.pop()
        node.stack = _program_stack(node.stack, value, checked)
        if node.__cause__ is not None:
            pending.append((node.__cause__, value.__cause__))
        if node.__context__ is not None:
            pending.append((node.__context__, value.__context__))
        # an exception group's exceptions, from python 3.11
        grouped = getattr(node, "exceptions", None) or ()
        pending.extend(zip(grouped, getattr(value, "exceptions", ())))
    return "".join(report.format())


def runs_transpiled_code(tb):
    """Whether a frame of `tb` runs a transpiled module's code: at the lines of its
    `.by`, as `_by_code` compiled it, or at those of the generated python, as the
    transpile of a `.by` saved since runs."""
    while tb is not None:
        filename = tb.tb_frame.f_code.co_filename
        if os.path.realpath(filename) in _BY_MAP or _by_key(filename) in _BY_SOURCES:
            return True
        tb = tb.tb_next
    return False


def _excepthook(etype, evalue, tb):
    """Report an exception the program did not catch as python does, with the excepthook python
    has: by's own frames, and those that ran before the program's first, left out of its
    traceback and of each exception chained to it. A `.by` module's frames are already at its
    lines. It reads no module of python's that python's own excepthook does not: `traceback`,
    which it imports from python 3.13 on, as the program would, and none before.

    A frame whose own location is not the one to report is the exception: one at the lines of a
    `.by` saved over since, which no longer has them, and one at those of the generated python
    of a `.by` saved since the run started, which stands for a `.by` line. Python's excepthook
    can only print where a frame is, so a traceback with one of those is formatted by
    `format_exception`, which imports `traceback` to do it."""
    # python prints the traceback once the program has ended, so printing it is not measured.
    # a profile cannot leave it out afterwards: `pstats` keeps one total for each caller of a
    # function, so the program's calls to a function the traceback calls too, and to what that
    # calls, would not be told apart from the traceback's. the program's other threads and its
    # own `atexit` handlers, which run after it, are measured again
    profiler = _PROFILER
    if profiler is not None:
        profiler.disable()
    try:
        tb = _trimmed(tb)
        _trim_chained(evalue, {id(evalue)})
        if evalue is not None:
            evalue.__traceback__ = tb
        if _located_as_run(evalue, tb, {}, {id(evalue)}):
            sys.__excepthook__(etype, evalue, tb)
            return
        try:
            text = format_exception(etype, evalue, tb)
        except Exception:
            # a `traceback` of the program's that is not the standard library's, which python's
            # own excepthook falls back from as well
            sys.__excepthook__(etype, evalue, tb)
        else:
            sys.stderr.write(text)
    finally:
        if profiler is not None:
            profiler.enable()


def _located_as_run(error, tb, checked, seen):
    # whether every frame of `tb`, and of each exception python reports with `error`, is where
    # the program's traceback names it (see `_excepthook`)
    while tb is not None:
        filename = tb.tb_frame.f_code.co_filename
        compiled_from = _BY_SOURCES.get(_by_key(filename))
        if compiled_from is not None and not _still_current(compiled_from, filename, checked):
            return False
        if os.path.realpath(filename) in _BY_MAP:
            return False
        tb = tb.tb_next
    for chained in (
        getattr(error, "__cause__", None),
        getattr(error, "__context__", None),
        *(getattr(error, "exceptions", None) or ()),
    ):
        if isinstance(chained, BaseException) and id(chained) not in seen:
            seen.add(id(chained))
            if not _located_as_run(chained, chained.__traceback__, checked, seen):
                return False
    return True


def _trimmed(tb):
    # the traceback `tb` with only the program's frames (see `_program_frames`), relinked
    entries = []
    while tb is not None:
        entries.append(tb)
        tb = tb.tb_next
    kept = [entries[index] for index in _program_frames([e.tb_frame.f_code.co_filename for e in entries])]
    for entry, after in zip(kept, kept[1:]):
        entry.tb_next = after
    if kept:
        kept[-1].tb_next = None
    return kept[0] if kept else None


def _trim_chained(error, seen):
    # every exception python reports with `error`, its cause, the one it was raised while
    # handling, and an exception group's, each with only the program's frames
    for chained in (
        getattr(error, "__cause__", None),
        getattr(error, "__context__", None),
        *(getattr(error, "exceptions", None) or ()),
    ):
        if isinstance(chained, BaseException) and id(chained) not in seen:
            seen.add(id(chained))
            chained.__traceback__ = _trimmed(chained.__traceback__)
            _trim_chained(chained, seen)


def _varint(out, value):
    while value >= 64:
        out.append(0x40 | (value & 63))
        value >>= 6
    out.append(value)


def _svarint(out, value):
    _varint(out, (-value << 1) | 1 if value < 0 else value << 1)


def _class_first_line(code, consts, by_line):
    """The bytecode and constants of `code`, with the `__firstlineno__` a class body records at
    the `.by` line of the class, which is what `inspect.getsource` starts reading the `.by` from.

    Python writes it into the body as a number rather than a location. A decorator the
    transpiler wrote above the class has no `.by` line, and the class starts on the next line
    that does. A class body whose constants have outgrown the one byte its load has room for
    keeps the number it has."""
    if sys.version_info < (3, 13) or "__firstlineno__" not in code.co_names:
        return code.co_code, consts
    load = None
    for instruction in _instructions(code):
        if instruction.opname == "STORE_NAME" and instruction.argval == "__firstlineno__":
            break
        load = instruction
    else:
        return code.co_code, consts
    if load is None or load.opname not in ("LOAD_CONST", "LOAD_SMALL_INT"):
        return code.co_code, consts
    last = max((line for _, _, line in code.co_lines() if line is not None), default=load.argval)
    line = load.argval
    while by_line(line) == 0 and line < last:
        line += 1
    first = by_line(line)
    bytecode = bytearray(code.co_code)
    if load.opname == "LOAD_SMALL_INT" and first < 256:
        bytecode[load.offset + 1] = first
        return bytes(bytecode), consts
    # the slot it was loaded from may hold what the body itself reads, `x = 3` in a class on line 3
    slot = next(
        (index for index, const in enumerate(consts) if type(const) is int and const == first),
        None,
    )
    if slot is None:
        slot, consts = len(consts), consts + (first,)
    if slot > 255:
        return code.co_code, consts
    if load.opname == "LOAD_CONST" and load.arg > 255:
        bytecode[load.offset - 1] = 0
    bytecode[load.offset] = _OPCODE.opmap["LOAD_CONST"]
    bytecode[load.offset + 1] = slot
    return bytes(bytecode), consts


class _Instruction:
    """An instruction of a code object, as `dis` reads it: at `offset`, its operation's name, its
    argument with every `EXTENDED_ARG` before it applied, and the value that names."""

    __slots__ = ("offset", "opname", "arg", "argval")

    def __init__(self, offset, opname, arg, argval):
        self.offset = offset
        self.opname = opname
        self.arg = arg
        self.argval = argval


def _instructions(code):
    """The instructions of `code`, python 3.13's and later, as `dis.get_instructions` reads them,
    which reads only the names and constants `_class_first_line` asks for: each `EXTENDED_ARG` an
    instruction of its own, and no inline cache, which follows an instruction in the bytecode."""
    bytecode = code.co_code
    caches = _OPCODE._inline_cache_entries
    extended = 0
    offset = 0
    while offset < len(bytecode):
        opname = _OPCODE.opname[bytecode[offset]]
        arg = bytecode[offset + 1] | extended
        extended = arg << 8 if opname == "EXTENDED_ARG" else 0
        if opname in ("LOAD_CONST",):
            argval = code.co_consts[arg]
        elif opname in ("STORE_NAME", "LOAD_NAME"):
            argval = code.co_names[arg]
        else:
            argval = arg
        yield _Instruction(offset, opname, arg, argval)
        offset += 2 * (1 + caches.get(opname, 0))


def _line_starts(code):
    """Where each line of `code` starts, as python 3.9's `dis.findlinestarts` reads its line table,
    `co_lnotab`: a pair for each place the line changes, its offset in the bytecode and the
    line."""
    increments = code.co_lnotab
    last = None
    line = code.co_firstlineno
    offset = 0
    for offset_increment, line_increment in zip(increments[0::2], increments[1::2]):
        if offset_increment:
            if line != last:
                yield offset, line
                last = line
            offset += offset_increment
        line += line_increment - 0x100 if line_increment >= 0x80 else line_increment
    if line != last:
        yield offset, line


# the type of a code object, which `types` names `CodeType`
_CODE = type(_line_starts.__code__)


def _relined(code, filename, by_line, width, by_span=None):
    """`code` and every code object it holds, named `filename`, with each location
    moved to the line `by_line` gives.

    With `by_span`, a location whose text is the author's — copied from the `.by`, with
    at most a qualifier the transpiler wrote in front of a name — is that text's in the
    `.by`, columns and all, and any other is at its `.by` line with no columns: the
    transpiler wrote it. Without, every location spans the whole of its line."""
    relined = _relined_one(code, filename, by_line, width, by_span)
    if _TRANSPILER_WRITTEN is not None and relined.co_firstlineno == 0:
        # line 0 says only that the transpiler wrote it; a profile needs to know what
        _TRANSPILER_WRITTEN[id(relined)] = (relined, code.co_filename, code.co_firstlineno)
    return relined


def _relined_one(code, filename, by_line, width, by_span):
    """`_relined`, for `code` itself.

    The line table's format is private to each python version: see `Objects/locations.md`
    (3.11 on) and `Objects/lnotab_notes.txt` (3.10, and 3.9 before it) in cpython. Only
    3.11 on has columns.
    """
    consts = tuple(
        _relined(const, filename, by_line, width, by_span)
        if isinstance(const, _CODE)
        else const
        for const in code.co_consts
    )
    first = _first_line(code, by_line)
    bytecode, consts = _class_first_line(code, consts, by_line)
    table = bytearray()
    if sys.version_info >= (3, 11):
        # an entry for each run of up to 8 code units at one location, in the long form,
        # which holds any line and column (a column of 0 is none), or the form for no
        # location
        def located(position):
            line, end_line, column, end_column = position
            if line is None:
                return None
            if by_span is None:
                at = by_line(line)
                return at, at, 0, width(at)
            span = by_span(line, end_line, column, end_column)
            if span is not None:
                return span
            return by_line(line), by_line(line), None, None

        locations = [located(position) for position in code.co_positions()]
        previous = first
        start = 0
        while start < len(locations):
            location = locations[start]
            end = start + 1
            while end < len(locations) and end - start < 8 and locations[end] == location:
                end += 1
            if location is None:
                table.append(0x80 | (15 << 3) | (end - start - 1))
            else:
                line, end_line, column, end_column = location
                table.append(0x80 | (14 << 3) | (end - start - 1))
                _svarint(table, line - previous)
                _varint(table, end_line - line)
                _varint(table, 0 if column is None else column + 1)
                _varint(table, 0 if end_column is None else end_column + 1)
                previous = line
            start = end
        return code.replace(
            co_code=bytecode,
            co_filename=filename,
            co_firstlineno=first,
            co_consts=consts,
            co_linetable=bytes(table),
        )
    if sys.version_info >= (3, 10):
        # a (bytecode length, line delta) pair for each range, -128 for no line
        previous = first
        for start, end, line in code.co_lines():
            size = end - start
            delta = -128
            if line is not None:
                line = by_line(line)
                delta = line - previous
                previous = line
                while delta > 127:
                    table += bytes((0, 127))
                    delta -= 127
                while delta < -127:
                    table += bytes((0, 256 - 127))
                    delta += 127
            while size > 254:
                table += bytes((254, delta & 255))
                delta = -128 if line is None else 0
                size -= 254
            table += bytes((size, delta & 255))
        return code.replace(
            co_filename=filename, co_firstlineno=first, co_consts=consts, co_linetable=bytes(table)
        )
    # a (bytecode offset delta, line delta) pair for each place the line changes
    offset, previous = 0, first
    for start, line in _line_starts(code):
        line = by_line(line)
        step, delta = start - offset, line - previous
        while step > 255:
            table += bytes((255, 0))
            step -= 255
        while delta > 127:
            table += bytes((step, 127))
            step, delta = 0, delta - 127
        while delta < -128:
            table += bytes((step, 128))
            step, delta = 0, delta + 128
        table += bytes((step, delta & 255))
        offset, previous = start, line
    return code.replace(
        co_filename=filename, co_firstlineno=first, co_consts=consts, co_lnotab=bytes(table)
    )


def _first_line(code, by_line):
    """The first line of `code` moved to the `.by` by `by_line`, as `_relined` moves it."""
    # a module's code starts at its first line whatever is written there, as python's
    # own does, rather than at line 0 when the transpiler wrote that line — an import
    # it needed — on its own. a profile names the module by it, `main.by:1(<module>)`
    return 1 if code.co_name == "<module>" else by_line(code.co_firstlineno)


def _by_lines(origin, compiling=False):
    """The `.by` the transpile at `origin` was transpiled from, as `_relined` takes
    it: its path, the `.by` line of each line of the `.py` (0 for one the transpiler
    wrote on its own), the width of each `.by` line, and the `.by` location of a span of
    the `.py` whose text is the author's (see `_by_span`).

    `None` when there is no `.by` to answer with, or it has changed since it was
    transpiled. The two files are read when a location of the module is first asked
    for, and once more for each further compile of it, `compiling`: a module compiled
    again — by `importlib.reload` — after its `.by` was saved over is compiled where it
    is, at the lines of the python that runs, rather than named after a `.by` it no
    longer stands for."""
    entry = _BY_MAP.get(_realpath(origin)) if origin else None
    if entry is None:
        return None
    key, (by_path, _) = entry
    if key in _STALE:
        return None
    if key in _LINES:
        if compiling and not _is_current(key, by_path):
            return None
        return _LINES[key]
    if not _is_current(key, by_path):
        return None
    with _open(by_path, "rb") as handle:
        by_source = handle.read()
    with _open(origin, "rb") as handle:
        generated = handle.read()
    _LINES[key] = _lookups(key, by_path, by_source, generated)
    return _LINES[key]


def _lookups(key, by_path, by_source, generated):
    """What `_by_lines` answers for the entry `key`, of the `.by` at `by_path`, read off the bytes
    of the `.by`, `by_source`, and of its transpile, `generated`."""
    lines = _line_table(key)
    widths = [len(line.rstrip(b"\r\n")) for line in by_source.split(b"\n")]

    def by_line(line):
        mapped = lines[line - 1] if line is not None and 0 < line <= len(lines) else None
        return 0 if mapped is None else mapped + 1

    def width(line):
        return widths[line - 1] if 0 < line <= len(widths) else 0

    columns = _unpack_columns(COLUMNS.get(key, ""), len(lines))
    generated_widths = [len(line.rstrip(b"\r\n")) for line in generated.split(b"\n")]

    def by_span(line, end_line, column, end_column):
        return _by_span(columns, generated_widths, width, line, end_line, column, end_column)

    return by_path, by_line, width, by_span


def _by_span(columns, generated_widths, width, line, end_line, column, end_column):
    """The `.by` location, 1-based lines and byte columns as python's own, of the span of a
    transpile from `column` of `line` to `end_column` of `end_line`, when its text is
    the author's: every byte of it copied from the `.by` or a qualifier the transpiler
    wrote in front of a name (`COLUMNS` says which), and what is copied one run of the
    `.by`. `None` for any other span, which the transpiler wrote."""
    if None in (line, end_line, column, end_column) or end_line < line:
        return None
    pieces = []
    for generated in range(line, end_line + 1):
        runs = columns[generated - 1] if 0 < generated <= len(columns) else ()
        at = column if generated == line else 0
        if generated == end_line:
            stop = end_column
        elif 0 < generated <= len(generated_widths):
            stop = generated_widths[generated - 1]
        else:
            return None
        for start, end, by_line, by_column in runs:
            if at >= stop:
                break
            if end <= at:
                continue
            if start > at:
                return None
            covered = min(end, stop)
            if by_line is not None:
                pieces.append((by_line + 1, by_column + (at - start), covered - at))
            at = covered
        if at < stop:
            return None
    if not pieces:
        return None
    for (line_before, column_before, length), (line_after, column_after, _) in zip(
        pieces, pieces[1:]
    ):
        follows = (line_after == line_before and column_after == column_before + length) or (
            line_after == line_before + 1
            and column_after == 0
            and column_before + length == width(line_before)
        )
        if not follows:
            return None
    first_line, first_column, _ = pieces[0]
    last_line, last_column, last_length = pieces[-1]
    return first_line, last_line, first_column, last_column + last_length


def project_line(path, line, column):
    """The line of the project file of the text at `column`, in bytes, of `line`, 1-based, of the
    file at `path`: a module's transpile moves text copied from its `.by` to the line it was
    copied from. `None` for text the transpiler wrote, and for a location past its line's end."""
    lines = _by_lines(path)
    if lines is None:
        return line
    _, _, _, by_span = lines
    span = by_span(line, line, column, column + 1)
    return None if span is None else span[0]


def project_location(path, line):
    """The project file a location stands for and the line of it, 1-based: a module's
    transpile moves to the line of its `.by`. A location in no transpile is its own.

    `line` is `None`, and so is the answer's, for the file as a whole, and for a line
    the transpiler wrote on its own."""
    lines = _by_lines(path)
    if lines is not None:
        by_path, by_line, _, _ = lines
        return by_path, (by_line(line) or None) if line is not None else None
    return path, line


def _compiled(source, filename):
    # a module compiled as python's own loader compiles it
    return compile(source, filename, "exec", dont_inherit=True)


def _by_code(origin, compile_source, filename):
    """The transpile at `origin` compiled by `compile_source` — `_compiled`, or as
    the loader `compile_like` names compiles it — and moved to the `.by` it was
    transpiled from.

    A program reads its own locations back — `traceback.format_exc()`, the file
    and line `warnings` attributes a warning to, `co_filename`, `inspect` — and
    python answers each from the code object. So the code object is named after
    the `.by` path, with every line the `.by` line it came from: the answer is then
    the author's wherever it is read, and the source line python shows beside it is
    read from the `.by` too. A line the transpiler wrote on its own — the scaffolding
    of a lowering — has no `.by` line, and says so as line 0. The runtime's helpers
    are not among them: they run from the copy of the runtime the module imports. Columns are the generated
    file's, so every location spans the whole of its `.by` line instead: python
    marks no part of a line a location covers, and reads what it can from the `.by`
    text.

    The `.py` is compiled from its text, as the loader that found it would, and only
    then moved to the `.by`: python 3.9 to 3.11 refuse, at the interpreter's
    recursion limit, a syntax tree nested deeper than the source they accept. A
    warning the compiler raises is moved to its `.by` line the same way, and so is
    the `SyntaxError` it raises for one the warning filters make an error.

    `None` when there is no `.by` to answer with, or it has changed since it was
    transpiled, which leaves the module to be compiled where it is.
    """
    lines = _by_lines(origin, compiling=True)
    if lines is None:
        return None
    _, by_line, width, by_span = lines
    # named as the module's `__file__` is, which python names a module's code after: the path the
    # module was found at, which a link on the way to it can make another than the map's
    by_path = filename
    with open(origin, "rb") as handle:
        source = handle.read()

    warnings = _compiling_warnings()
    # the project's own `warnings`, which python reports what compiling a module warns of through
    # once the program imports it, is not imported before the program does: what compiling warns
    # of is reported where python reports it then, at the transpile's lines
    with warnings.catch_warnings(record=True) if warnings is not None else _no_warnings() as caught:
        try:
            code = compile_source(source, origin)
        except SyntaxError as error:
            # a warning the filters turn into an error (`-W error`) is raised by the
            # compiler as a `SyntaxError` at the line it would have warned about, so
            # it is moved to the `.by` like the warning. its columns are the
            # generated file's, which is why it points at no part of the line
            line = by_line(error.lineno) if error.filename == origin else 0
            if line == 0:
                raise
            text = _source_line(by_path, line) or None
            raise SyntaxError(error.msg, (by_path, line, None, text)) from None
    for warning in caught or ():
        if warning.filename == origin:
            warnings.warn_explicit(
                warning.message, warning.category, by_path, by_line(warning.lineno)
            )
        else:
            warnings.warn_explicit(
                warning.message, warning.category, warning.filename, warning.lineno
            )
    return _relined(code, by_path, by_line, width, by_span)


def _compiling_warnings():
    # the `warnings` the program has, or would have from the standard library, `None` where the
    # project has a module of that name the program has not imported yet
    warnings = sys.modules.get("warnings")
    if warnings is None and "warnings" not in TOP_LEVEL:
        import warnings
    return warnings


class _no_warnings:
    # what catching nothing of what compiling warns of is, as `warnings.catch_warnings` is used
    def __enter__(self):
        return None

    def __exit__(self, *exc_info):
        return False


class _ByFinder:
    """Finds by's own modules and distributions wherever `sys.path` points, and tells a module of
    another's, once the program has imported it, what it cannot know: `pkgutil` and test discovery
    the `.by` modules of a directory (see `_AS_BUILT`), and django's `test` command to report the
    tests it runs, when `BY_TEST_REPORTER` asks for it."""

    def find_spec(self, fullname, path=None, target=None):
        own = _OWN_MODULES.get(fullname)
        if own is not None:
            return _bootstrap_external.spec_from_file_location(fullname, own)
        if fullname == "pkgutil" and path is None:
            return self._telling(_tell_pkgutil, fullname, path, target)
        if fullname in _DISCOVERIES:
            return self._telling(_tell_discovery, fullname, path, target)
        if fullname == _DJANGO_TEST_COMMAND and os.environ.get("BY_TEST_REPORTER"):
            return self._telling(_tell_django, fullname, path, target)
        return None

    def _telling(self, tell, fullname, path, target):
        # the spec of `fullname` the finders after this one find, whose module is told, once it has
        # run, by `tell`
        found = False
        for finder in list(sys.meta_path):
            if finder is self:
                found = True
                continue
            find = getattr(finder, "find_spec", None)
            spec = find(fullname, path, target) if found and find is not None else None
            if spec is not None:
                break
        else:
            return None
        loader = spec.loader
        if loader is None or not hasattr(loader, "exec_module"):
            return spec

        def exec_module(module):
            del loader.exec_module
            loader.exec_module(module)
            tell(module)

        loader.exec_module = exec_module
        return spec

    def find_distributions(self, context=None):
        """The distributions of by's own that `context` asks for, on a path that does not
        hold the run directory, where python's own finder does not see them: the one that
        names `_by_pytest` as a pytest plugin, for a program that runs pytest.

        They are made by the `importlib.metadata` that asks, which has been imported by the time
        it does, or the backport of it that does."""
        metadata = sys.modules.get(
            "importlib.metadata" if context is None else type(context).__module__
        )
        if metadata is None:
            return
        if context is None:
            context = metadata.DistributionFinder.Context()
        if _RUN_DIR in map(os.path.realpath, context.path):
            return
        wanted = context.name
        for directory in _OWN_DISTRIBUTIONS:
            distribution = metadata.Distribution.at(os.path.join(_RUN_DIR, directory))
            if wanted is None or _normalized(distribution.name) == _normalized(wanted):
                yield distribution


def _normalized(name):
    # a distribution's name as packaging compares it: each run of `-`, `_` and `.` one `-`, and in
    # lower case
    out = []
    for character in name.lower():
        if character in "-_.":
            if not out or out[-1] != "-":
                out.append("-")
        else:
            out.append(character)
    return "".join(out)


def _tell_pkgutil(module):
    # `pkgutil` lists what a finder of python's own finds, which `_ByDirectoryFinder` is one of to
    # everything that asks which kind of finder it is
    register = getattr(getattr(module, "iter_importer_modules", None), "register", None)
    if register is not None:
        register(_ByDirectoryFinder, _iter_by_directory_modules)
        register(_ByProjectFinder, _iter_project_modules)


# the modules that look for test modules in the directories of a project: unittest's loader, whose
# discovery django's runner, and any other runner, calls, its command line, which is given a file by
# its path, and the runner of django's, which looks for the directory the packages holding the tests
# are in
_DISCOVERIES = frozenset(("unittest.loader", "unittest.main", "django.test.runner"))


def _tell_discovery(module):
    if module.__dict__.get("os") is os:
        module.os = _AS_BUILT


def _is_module_file(by_path):
    # whether `by_path` is a `.by` the program imports a module from: one of the map, or one added
    # since the run started, which `by` is asked about as an import of it asks
    if not os.path.isfile(by_path) or _by_key(by_path) in _LEFT_OUT:
        return False
    if is_program_module(by_path):
        return True
    directory = _real_directory(os.path.dirname(os.path.abspath(by_path)))
    # one `by` finds does not parse is a module python finds and cannot import
    return _laid_out_directory(directory) and (_added(by_path) or _uncompilable(by_path))


def _is_left_out(path):
    # whether the project file or directory at `path` is one the build leaves out, whose modules the
    # program does not import
    key = _by_key(os.path.abspath(path))
    if key in _LEFT_OUT:
        return True
    directory, name = os.path.split(key)
    # a module made since the run started, which an import of it asks `by` about
    return (
        name.endswith(".py")
        and directory in _LAID_OUT
        and key not in _MODULES
        and os.path.isfile(key)
        and not _laid_out(key)
    )


def _is_below_left_out(path):
    # whether `path`, or a directory above it, is left out
    path = os.path.abspath(path)
    while True:
        if _is_left_out(path):
            return True
        above = os.path.dirname(path)
        if above == path:
            return False
        path = above


class _PathAsBuilt:
    """`os.path`, where a build writes what it answers about a `.by` module, and leaves out what it
    does: see `_OsAsBuilt`."""

    def __getattr__(self, name):
        return getattr(os.path, name)

    def isfile(self, path):
        if not isinstance(path, (str, os.PathLike)):
            return os.path.isfile(path)
        path = os.fspath(path)
        if not isinstance(path, str) or not path.endswith(".py"):
            return os.path.isfile(path)
        if _is_below_left_out(os.path.dirname(path) or os.curdir):
            return False
        if os.path.isfile(path):
            return not _is_left_out(path)
        if _is_module_file(path[: -len(".py")] + ".by"):
            return True
        # the empty initializer of a directory the checker reads as a package without one
        directory, name = os.path.split(os.path.abspath(path))
        return name == "__init__.py" and (
            is_package_in_place(directory) or _added_package(_real_directory(directory))
        )

    def isdir(self, path):
        return os.path.isdir(path) and not (
            isinstance(path, str) and _is_below_left_out(path)
        )

    def exists(self, path):
        if isinstance(path, str) and path.endswith(".py"):
            return self.isfile(path) or os.path.isdir(path)
        return os.path.exists(path) and not (
            isinstance(path, str) and os.path.isdir(path) and _is_below_left_out(path)
        )

    def abspath(self, path):
        path = os.path.abspath(path)
        if isinstance(path, str) and path.endswith(".by") and _is_module_file(path):
            return path[: -len(".by")] + ".py"
        return path


class _OsAsBuilt:
    """`os`, as code that looks for python modules by their files reads it in a program run in place.

    Such code never asks python's import system what modules there are. It lists a directory, goes
    by the suffix of each file, and takes a directory with an `__init__.py` for a package, none of
    which a `.by` is or a directory without an initializer has, and all of which a file of the
    project the build leaves out can be. So what it reads is answered as it is in a build: each `.by`
    module is its `.py`, a package has its initializer, and what is left out is not there. What it
    finds it imports by name, which finds the `.by`."""

    path = _PathAsBuilt()

    def __getattr__(self, name):
        return getattr(os, name)

    def listdir(self, path="."):
        names = os.listdir(path)
        if isinstance(path, os.PathLike):
            path = os.fspath(path)
        if not isinstance(path, str):
            return names
        return [
            name[: -len(".by")] + ".py"
            if name.endswith(".by") and _is_module_file(os.path.join(path, name))
            else name
            for name in names
        ]


_AS_BUILT = _OsAsBuilt()


# the module of the command `manage.py test` is
_DJANGO_TEST_COMMAND = "django.core.management.commands.test"


def _tell_django(module):
    import django

    # the runner of an older django is not the one `_by_django` reports
    if django.VERSION >= (4, 0):
        import _by_django

        _by_django.report(module)


# the types of loader that compile a module themselves, each with how it compiles one and
# whether it would compile a `.by` module, from `compile_like`
_COMPILERS = {}


def compile_like(loader_type, compile_source, compiles):
    """Compile a `.by` module as a loader of `loader_type` would compile it, as
    `compile_source(loader, source, filename)` answers — the code object a loader of
    that type would execute — and then moved to the `.by`.

    Such a loader is an import hook that puts itself in `sys.meta_path`, as pytest's
    assertion rewriter does before it loads the plugin that calls this, and finds no `.by`:
    a `.by` is found by `_ByDirectoryFinder` alone. So `_ByModuleLoader` asks each finder of
    `loader_type` in `sys.meta_path` whether it would compile the module,
    `compiles(finder, fullname, by_path)`, and compiles it as `compile_source` answers for the
    first that would.
    """
    _COMPILERS[loader_type] = (compile_source, compiles)


class _ByModuleLoader(_bootstrap_external.FileLoader, _bootstrap_external.SourceLoader):
    """The loader of a `.by` module of the program.

    Its `path`, which python names the module's `__file__` and its spec's origin after, is the
    `.by` in the project, so what python finds beside it is the project's. Its code is the
    module's transpile, compiled by `_by_code` at the `.by`'s lines: the one the run made, or for
    a `.by` saved since, the one `_current_key` has `by` make as it is loaded, on an import and on
    a reload alike.

    It is no `SourceFileLoader`, whose source a tool would read as python: a `.by` is not. And
    it writes no bytecode, which python would put in a `__pycache__` beside the `.by`, where it
    is the cache of a `.py` of the same name.
    """

    def get_code(self, fullname):
        held = _BOOT.hold()
        key = _current_key(self.path)
        # a `.by` saved since the run started whose source no longer parses: python raises its
        # `SyntaxError` as it imports or reloads a `.py` that does not
        if _uncompilable(self.path):
            raise _compile_error(self.path)
        compile_source = _in_place_compiler(fullname, self.path)
        try:
            code = _by_code(key, compile_source, self.path)
            if code is not None:
                _COMPILED_WITH[_by_key(self.path)] = compile_source
                return code
            # a `.by` saved over since it was transpiled, which `by` could not transpile again, as
            # `_retranspiled` has said: what was transpiled runs, at the lines of its python
            with open(key, "rb") as handle:
                return compile_source(handle.read(), key)
        except FileNotFoundError:
            if os.path.isfile(key):
                raise
            raise ImportError(_gone(self.path, held), name=fullname, path=self.path) from None

    def set_data(self, path, data, *, _mode=0o666):
        pass


def _gone(by_path, held):
    """Why a module of the program whose transpile the run cache no longer holds is not imported:
    one whose run directory this python no longer held, `held`, having closed the descriptor it
    held it through, can have been collected since. What the cache still holds of a collected run
    directory is read all the same, and only a module it holds nothing of is refused."""
    if held:
        return f"the run cache no longer holds the transpile of {by_path}"
    return (
        f"the run cache no longer holds the transpile of {by_path}: it has collected {_RUN_DIR}, "
        "which this python stopped holding when it closed the descriptor it held it through"
    )


def _in_place_compiler(fullname, by_path):
    """How the `.by` module `fullname` at `by_path` of the program is compiled: as the
    first import hook in `sys.meta_path` that `compile_like` was told of compiles it, when one
    would, and otherwise as python's own loader compiles a module."""
    for finder in sys.meta_path:
        compile_source, compiles = _COMPILERS.get(type(finder), (None, None))
        if compiles is not None and compiles(finder, fullname, by_path):
            return lambda source, filename: compile_source(finder, source, filename)
    return _compiled


def is_by_module(path):
    """Whether `path` is a `.by` module of the program it has a transpile of."""
    return _by_key(path) in _BY_SOURCES


def is_program_module(path):
    """Whether `path` is a `.by` module of the program: one it has a transpile of, or one python
    cannot compile, which raises the error python raises for that as it is imported."""
    return is_by_module(path) or _uncompilable(path)


# what compiled each `.by` module of the program the last time it was loaded, by its key
_COMPILED_WITH = {}


def compiled_with(path):
    """What compiled the transpile of the `.by` module of the program at `path` the last time it
    was loaded, at the `.by`: `_compiled`, or as the loader `compile_like` names compiles it, as
    `compile_source(source, filename)` answers. `None` for a module not loaded so."""
    return _COMPILED_WITH.get(_by_key(path))


def is_project_module(path):
    """Whether `path` is a module of the program's in the project, a `.by` or one of python's."""
    key = _by_key(path)
    return key in _BY_SOURCES or key in _MODULES or _uncompilable(path)


def transpile_of(path):
    """The transpile of the `.by` module of the program at `path`, as the run made it, or `None`
    for a path that is none."""
    return _BY_SOURCES.get(_by_key(path))


def held_transpile(path):
    """The transpile of the `.by` module of the program at `path` as the run holds it, for a reader
    that tells where in the `.by` something python compiled from it is: its path, the bytes of the
    transpile and of the `.by`, how a code object compiled from the transpile is moved to the `.by`
    as `_by_code` moves the module's, and the first line it is moved to, and the `.by` location of
    a span of the transpile whose text is the author's (see `_by_span`). `None` for a path that is no `.by` module, and when either
    file is no longer the one the map describes, which is said nowhere: a reader leaves out what it
    would have told. The two files are read again only once either has been written since they
    were last read."""
    key = transpile_of(path)
    if key is None or key in _STALE or _SHA256 is None:
        return None
    by_path = SOURCEMAP[key][0]
    digests = DIGESTS.get(key)
    if digests is None:
        return None
    try:
        files = (file_signature(key), file_signature(by_path))
    except OSError:
        return None
    known = _HELD.get((key, path))
    if known is not None and known[0] == files:
        return known[1]
    read = []
    for file, spec in ((key, digests["py"]), (by_path, digests["by"])):
        algorithm, _, expected = spec.partition(":")
        try:
            with _open(file, "rb") as handle:
                held = handle.read()
        except OSError:
            return None
        if algorithm != "sha256" or _SHA256(held).hexdigest() != expected:
            read = None
            break
        read.append(held)
    try:
        # a file saved over while it was read is read again the next time
        if (file_signature(key), file_signature(by_path)) != files:
            return None
    except OSError:
        return None
    held = None
    if read is not None:
        _, by_line, width, by_span = _lookups(key, by_path, read[1], read[0])

        def relined(code):
            return _relined(code, path, by_line, width, by_span)

        def first_line(code):
            return _first_line(code, by_line)

        held = key, read[0], read[1], relined, first_line, by_span
    _HELD[(key, path)] = files, held
    return held


# what `held_transpile` read of each entry, by its key and the path it was asked for, with what told
# the two files it read from files saved over since
_HELD = {}


def file_signature(path):
    """What tells the file at `path` read before from one saved over since: a write moves its
    change time, which no program sets back."""
    found = _stat(path)
    return (found.st_ino, found.st_size, found.st_mtime_ns, found.st_ctime_ns)


def is_transpile(path):
    """Whether `path` is the transpile of a `.by` module, at which python runs the module when it
    is compiled where it is rather than at the `.by`, as one whose `.by` changed since it was
    transpiled is."""
    return _realpath(path) in _BY_MAP


def package_directory(spec):
    """The directory of the package of the program run in place that `spec` is the spec of, which
    the program imports out of its `__init__.by` or as a directory the checker reads as a package
    without an initializer, and `None` for a spec of any other module."""
    if (
        spec is None
        or not spec.submodule_search_locations
        or not isinstance(spec.loader, (_ByModuleLoader, _ByDirectoryPackageLoader))
    ):
        return None
    return os.path.dirname(spec.origin)


def is_package_in_place(path):
    """Whether the program imports the directory at `path` as a package of its own:
    one with an `__init__.by`, or a directory the checker reads as a package without an
    initializer. A directory with an initializer of python's own is python's to answer for."""
    real = _by_key(path)
    return is_program_module(os.path.join(real, "__init__.by")) or real in _BY_PACKAGES


class _ByDirectoryPackageLoader(_bootstrap_external.FileLoader, _bootstrap_external.SourceLoader):
    """The loader of a directory the checker reads as a package without an initializer, in a
    program run in place.

    It is a regular package, as a build makes it with an empty `__init__.py`, rather than the
    namespace package python would make of a directory without one. Its `path` is that
    initializer, which is not there, so `__file__` and what python finds beside it are the
    directory's, and its code is empty.
    """

    def get_code(self, fullname):
        return _compiled(b"", self.path)

    def get_source(self, fullname):
        return ""

    def set_data(self, path, data, *, _mode=0o666):
        pass


class _ByExtensionLoader(_ByModuleLoader):
    """The loader of a `.by` module of a program run in place that `by run --compiled` built an
    extension of, imported under the name it was built for, and as it was when it was built.

    The module is the extension, which names its types after the module it was built as, so a
    class's `__module__` is the name the program imports it under. Its `path`, which python names
    the module's `__file__` and its spec's origin after, is the `.by`, as for `_ByModuleLoader`,
    and its code, which `runpy` asks for to run a module as `__main__`, is the module's transpile,
    an extension having none.
    """

    def __init__(self, fullname, path, extension):
        super().__init__(fullname, path)
        self._by_extension = extension

    def create_module(self, spec):
        import _imp

        _BOOT.hold()
        return _imp.create_dynamic(
            _bootstrap.ModuleSpec(spec.name, self, origin=self._by_extension)
        )

    def exec_module(self, module):
        import _imp

        _imp.exec_dynamic(module)


class _ByUncompilableLoader(_ByModuleLoader):
    """The loader of a module of a program run in place python cannot compile, which the run has
    no transpile of: as python's loader of a `.py` it cannot compile, it raises the error that
    says why, at its place in the `.by`."""

    def get_code(self, fullname):
        # no frame of python's own loader is in what pytest reports of an error it raises either
        __tracebackhide__ = True
        raise _compile_error(self.path)


def _compile_error(path):
    # the exception python raises for the `.by` at `path`, which it cannot compile: a
    # `SyntaxError`, or the `IndentationError` or `TabError` it is, and for one that cannot be read
    # what reading it raises
    __tracebackhide__ = True
    error = _UNCOMPILABLE[_by_key(path)]
    if error["digest"] is None:
        try:
            _open(path, "rb").close()
        except OSError as unreadable:
            return unreadable
    exception = getattr(builtins, error["class"])
    if not issubclass(exception, SyntaxError):
        return exception(error["message"])
    line = error["line"]
    text = (_source_line(path, line) or None) if line is not None else None
    location = (path, line, error["column"], text)
    if sys.version_info >= (3, 10):
        location += (error["end_line"], error["end_column"])
    return exception(error["message"], location)


def _uncompilable(path):
    # whether the `.by` at `path` is a module of the program python cannot compile, while it holds
    # what it did when that was found, or, for one that could not be read, while it cannot be. one
    # saved since is asked of `by` as one added is
    error = _UNCOMPILABLE.get(_by_key(path))
    if error is None:
        return False
    if error["digest"] is None:
        try:
            _open(path, "rb").close()
        except OSError:
            return True
        return False
    return _digest_matches(path, error["digest"])


def _by_module_loader(fullname, path):
    """The loader of the `.by` module at `path` of a program run in place, imported as `fullname`:
    its extension, when `by run --compiled` built one for that name of the `.by` as it is, and
    otherwise its transpile. A module saved since runs its transpile, which `_ByModuleLoader`
    has `by` make again, until a run builds the extension of it as it is then. One python cannot
    compile raises the error python raises for it."""
    if _by_key(path) not in _BY_SOURCES and _uncompilable(path):
        return _ByUncompilableLoader(fullname, path)
    built = _BY_EXTENSIONS.get(_by_key(path))
    if built is not None and built[0] == fullname and _digest_matches(path, built[2]):
        return _ByExtensionLoader(fullname, path, built[1])
    return _ByModuleLoader(fullname, path)


def _by_module_spec(fullname, path, package_dir=None):
    loader = _by_module_loader(fullname, path)
    spec = _bootstrap_external.spec_from_file_location(
        fullname,
        path,
        loader=loader,
        submodule_search_locations=None if package_dir is None else [package_dir],
    )
    spec.cached = None
    return spec


def _directory_package_spec(fullname, package_dir):
    # the spec of a directory the checker reads as a package without an initializer
    initializer = os.path.join(package_dir, "__init__.py")
    spec = _bootstrap_external.spec_from_file_location(
        fullname,
        initializer,
        loader=_ByDirectoryPackageLoader(fullname, initializer),
        submodule_search_locations=[package_dir],
    )
    spec.cached = None
    return spec


def module_spec_at(fullname, path):
    """The spec of the module of the program run in place at `path`, imported as `fullname`: a
    `.by` module, or a package of the program by its directory. `None` for any other path."""
    path = os.fspath(path)
    if is_program_module(path):
        return _by_module_spec(fullname, path)
    if not os.path.isdir(path) or not is_package_in_place(path):
        return None
    initializer = os.path.join(path, "__init__.by")
    if is_program_module(initializer):
        return _by_module_spec(fullname, initializer, path)
    return _directory_package_spec(fullname, path)


class _ByDirectoryFinder(_bootstrap_external.FileFinder):
    """Python's own finder for a directory of a program run in place, which also finds the `.by`
    modules in it and the packages the checker reads without an initializer.

    A name is looked for as python looks for it: a package before a module. A package is one
    with an `__init__.by`, one with an initializer of python's own, or a directory package, in
    that order, and a module a `.by` before python's own. `by run` has refused a project in
    which a `.by` and a `.py` are one module, so the `.by` is ahead of only an extension module,
    which the checker cannot read.

    A `.by` the map has no entry for, one added since the run started, and a directory python
    would make a namespace package of that holds one, which can make it a package, are asked of
    `by`, which answers as the run would have.
    """

    def __init__(self, path, real):
        super().__init__(path, *_bootstrap_external._get_supported_file_loaders())
        self._by_real = real

    def invalidate_caches(self):
        # what was read of the directories below, as what python's finder read of its own
        _LISTINGS.clear()
        _REAL_DIRECTORIES.clear()
        super().invalidate_caches()

    def find_spec(self, fullname, target=None):
        tail = fullname.rpartition(".")[2]
        package_dir = os.path.join(self.path, tail)
        real_package_dir = os.path.join(self._by_real, tail)
        # python's own answer first, which also reads the directory's entries afresh when it has
        # changed: what is in it is then known without looking again
        spec = super().find_spec(fullname, target)
        # python looks a name up among the names the directory holds, none of which has a separator
        # in it: a path is no module's name
        if os.sep in tail or (os.altsep is not None and os.altsep in tail):
            return spec
        listed = self._path_cache
        # the map keeps it with its directory's links resolved, and `by` is asked about it as found
        found = os.path.join(real_package_dir, "__init__.by")
        # a `.by` the map has an entry for is one only while it is there: deleted or renamed since
        # the run started, it is no module, as the built program would have none of it once built
        # again
        if os.path.isfile(found) and (
            _by_key(found) in _BY_SOURCES
            or _uncompilable(found)
            or (tail in listed and (_added(found) or _uncompilable(found)))
        ):
            return _by_module_spec(fullname, os.path.join(package_dir, "__init__.by"), package_dir)
        if spec is not None and spec.loader is not None and spec.submodule_search_locations:
            return spec
        is_namespace = spec is not None and spec.loader is None
        if real_package_dir in _BY_PACKAGES or (
            is_namespace and _added_package(real_package_dir)
        ):
            return _directory_package_spec(fullname, package_dir)
        module = os.path.join(self._by_real, tail + ".by")
        if os.path.isfile(module) and (
            module in _BY_SOURCES
            or _uncompilable(module)
            or (tail + ".by" in listed and (_added(module) or _uncompilable(module)))
        ):
            return _by_module_spec(fullname, os.path.join(self.path, tail + ".by"))
        return spec


class _ByProjectFinder(_ByDirectoryFinder):
    """The finder of a directory of the project a build lays out, which a program run in place
    imports from as python imports from the same directory of the build's mirror of the project: a
    module, a package and a portion of a namespace package the build leaves out, which the built
    program cannot import, is not found, and a package the build writes its copy of the runtime in
    has the one beside the runner as its `_by_runtime`. A `.by` module, and a directory a `.by`
    makes a package, added since the run started, is found as `by` answers it is a module of the
    program (see `_added`)."""

    def find_spec(self, fullname, target=None):
        tail = fullname.rpartition(".")[2]
        spec = super().find_spec(fullname, target)
        if spec is not None and spec.loader is None:
            # a portion of a namespace package, which is one only where the build lays it out
            portions = [
                path
                for path in spec.submodule_search_locations or ()
                if _laid_out_directory(_real_directory(path))
            ]
            if not portions:
                return None
            spec.submodule_search_locations = portions
            return spec
        if spec is not None and spec.submodule_search_locations is not None:
            found = _real_directory(spec.submodule_search_locations[0])
            if found in _LAID_OUT or _added_package_spec(found, spec):
                _LAID_OUT.add(found)
                return spec
            return None
        if spec is not None and _laid_out(spec.origin):
            return spec
        if tail == _RUNTIME_MODULE and self._by_real in _RUNTIME_PACKAGES:
            # the build's copy of the runtime in this package, which is the one beside the runner
            return _bootstrap_external.spec_from_file_location(
                fullname, os.path.join(_RUN_DIR, _RUNTIME_MODULE + ".py")
            )
        return None

    def iter_modules(self, prefix=""):
        return _iter_project_modules(self, prefix)


def _laid_out_directory(directory):
    # whether the project directory `directory` is one the build lays out: one of `DIRECTORIES`, or
    # one made since the run started below one of them that `by` answers the build lays out
    if directory in _LAID_OUT:
        return True
    if os.path.dirname(directory) not in _LAID_OUT or _placed(directory) is None:
        return False
    _LAID_OUT.add(directory)
    return True


def _added_package_spec(directory, spec):
    # whether `spec`, of a package in `directory`, which no laid out directory is, is one a `.by`
    # added since the run started makes: its initializer a `.by` `by` answered is a module of
    # the program, or a directory `by` answered is a package without one
    initializer = spec.origin or ""
    return (os.path.basename(initializer) == "__init__.by" and _laid_out(initializer)) or (
        directory in _BY_PACKAGES
    )


def _laid_out(path):
    # whether the module file at `path`, of a laid out project directory, is one the build lays
    # out: one of `MODULES`, a `.by` added since the run started that `by` answered is
    # one, or another file added since that `by` answers the build would lay out
    key = _by_key(path or "")
    if key in _MODULES or key in _BY_SOURCES or _uncompilable(path or ""):
        return True
    if key.endswith(".by") or not os.path.isfile(key):
        return False
    return _placed(key) is not None


# what `by` answered of each path asked whether the build would lay it out, with the modification
# time it had then: its path below the project root for a directory, `""` for a file the build
# lays out as a module, and `None` for neither
_PLACED = {}


def _placed(path):
    """Whether a build would lay `path` out, a directory or a module file of the project made since
    the run started, as `by` answers it: its path below the project root for a directory, `""` for
    a file it lays out as a module, and `None` where it lays none of it out. Asked again once the
    path has changed."""
    try:
        modified = os.stat(path).st_mtime
    except OSError:
        return None
    known = _PLACED.get(path)
    if known is not None and known[0] == modified:
        return known[1]
    placed = None
    try:
        result = _run_by(["retranspile", _RUN_DIR, path])
    except OSError:
        pass
    else:
        answers, _ = _retranspile_answers(result, 1)
        answer = answers[0] if answers else None
        if answer is not None and "tree" in answer:
            placed = answer["tree"]
        elif answer is not None and answer.get("laidOut") is True:
            placed = ""
    _PLACED[path] = (modified, placed)
    if placed == "":
        _MODULES.add(path)
    return placed


def _iter_project_modules(importer, prefix=""):
    """What `pkgutil.iter_modules` lists of a laid out directory of the project a program run in
    place imports from: the modules and packages its finder finds, as python lists a directory's,
    and the build's copy of the runtime where it writes one."""
    listed = set()
    found = []
    for name, is_package in _iter_by_directory_modules(importer, ""):
        listed.add(name)
        spec = importer.find_spec(name)
        if spec is not None and spec.loader is not None:
            found.append((name, is_package))
    if importer._by_real in _RUNTIME_PACKAGES and _RUNTIME_MODULE not in listed:
        found.append((_RUNTIME_MODULE, False))
    for name, is_package in sorted(found):
        yield prefix + name, is_package


class _ByScriptFinder:
    """The finder of a `.by` of a program run in place as a path on `sys.path`, which is what
    python makes of a file a python the program starts runs as a script by its path:
    `python app.by`, and `multiprocessing`'s spawn re-running the program's `__main__`, which is
    `runpy.run_path`. Each asks the path hooks about the file, and runs `__main__` out of what
    they answer, as it runs a zip file's.

    `__main__` is the `.by`, the code `_ByModuleLoader` gives it, so it runs as the program's
    modules run, at its lines. python makes it `__main__` as it does a zip file's: in no
    package, `__file__` the `.by`, and with the spec that found it, named `__main__`. Every other
    name is looked for in the file's directory, which python puts at the head of `sys.path` for a
    script."""

    def __init__(self, path, real):
        self.path = path
        directory = os.path.dirname(path)
        finder = (
            _ByProjectFinder if os.path.realpath(directory) in _LAID_OUT else _ByDirectoryFinder
        )
        self._by_directory = finder(directory, os.path.dirname(real))

    def find_spec(self, fullname, target=None):
        if fullname == "__main__":
            return _by_module_spec("__main__", self.path)
        return self._by_directory.find_spec(fullname, target)

    def invalidate_caches(self):
        self._by_directory.invalidate_caches()

    def iter_modules(self, prefix=""):
        if isinstance(self._by_directory, _ByProjectFinder):
            return _iter_project_modules(self._by_directory, prefix)
        return _iter_by_directory_modules(self._by_directory, prefix)


def _is_by_package(path, real):
    # a package the finder of a directory of a program run in place finds: one with an
    # `__init__.by`, a directory package, or one with an initializer of python's own
    if is_package_in_place(real) or os.path.isfile(os.path.join(path, "__init__.by")):
        return True
    try:
        names = os.listdir(path)
    except OSError:
        return False
    return any(_module_name(name) == "__init__" for name in names)


def _module_name(file_name):
    # the module a file named `file_name` is, as `inspect.getmodulename` reads it: its name without
    # the longest of the suffixes python imports a module from that it ends with
    for suffix in _MODULE_SUFFIXES:
        if file_name.endswith(suffix):
            return file_name[: -len(suffix)]
    return None


_MODULE_SUFFIXES = sorted(
    _bootstrap_external.SOURCE_SUFFIXES
    + _bootstrap_external.BYTECODE_SUFFIXES
    + _bootstrap_external.EXTENSION_SUFFIXES,
    key=len,
    reverse=True,
)


def _iter_by_directory_modules(importer, prefix=""):
    """What `pkgutil.iter_modules` lists of a directory of a program run in place: the modules and
    packages its finder finds, the `.by` ones among them, listed as python lists a directory's,
    in the order of their file names, a package before a module of its name. django finds a
    management command written in basedpython this way."""
    try:
        names = sorted(os.listdir(importer.path))
    except OSError:
        return
    listed = set()
    for name in names:
        path = os.path.join(importer.path, name)
        real = os.path.join(importer._by_real, name)
        if os.path.isdir(path):
            if "." in name or not _is_by_package(path, real):
                continue
            module, is_package = name, True
        else:
            module = _module_name(name)
            if module is None and name.endswith(".by"):
                module = name[: -len(".by")]
            is_package = False
        if not module or module == "__init__" or "." in module or module in listed:
            continue
        listed.add(module)
        yield prefix + module, is_package


def _install_finders():
    """Find the modules of a program run in place as a build's mirror of the project holds them: a
    path hook in front of python's that serves each project directory the build lays out (see
    `_ByProjectFinder`), wherever `sys.path` holds it, and each `.by` run as a script by its path,
    and `pkgutil`'s listing of them."""

    def finder(path):
        real = os.path.realpath(path or os.getcwd())
        if os.path.isdir(real) and _laid_out_directory(real):
            return _ByProjectFinder(path, real)
        key = _by_key(path or os.getcwd())
        if key in _BY_SOURCES:
            return _ByScriptFinder(path, key)
        raise ImportError("no basedpython module is in " + repr(path))

    sys.path_hooks.insert(0, finder)
    # a finder python already made for a laid out directory, before there was the hook
    for entry in list(sys.path_importer_cache):
        if isinstance(entry, str) and os.path.realpath(entry or os.getcwd()) in _LAID_OUT:
            del sys.path_importer_cache[entry]
    # a `pkgutil` imported already, by what python ran as it started, is told now, and one imported
    # later as it is (see `_ByFinder`)
    if "pkgutil" in sys.modules:
        _tell_pkgutil(sys.modules["pkgutil"])
    for name in _DISCOVERIES:
        if name in sys.modules:
            _tell_discovery(sys.modules[name])


def _install_in_place(head):
    """Run the program in place: with `head`, the directory python puts at the head of `sys.path`
    for how the program starts, there where python put this file's, the project's search paths
    where `by check` reads them, and its modules found as the build's mirror of the project holds
    them, by it and by every python it starts (see `_install_finders`).

    The search paths are the extra paths of the project's configuration, the entries of the
    `PYTHONPATH` the program was started with, and the module roots, in that order, after the
    head and ahead of the standard library and the installed packages: a python the program starts
    is given them through its `PYTHONPATH`, as the built program's launcher gives them, behind the
    `boot` directory of the run, whose `sitecustomize` gives it the import support. A python started
    with `-E`, `-I` or `-S` reads no `PYTHONPATH`, and gets nothing of the program's, as one the
    built program starts so gets nothing of the project.

    `by run` starts this python with that `boot` directory at the head of its `PYTHONPATH`, so
    python's `site` runs the run's `sitecustomize` and no other, and once the import support is in
    place this runs the next `sitecustomize` on `sys.path`, the project's where a module root holds
    one, as the run's `sitecustomize` runs it in a python the program starts."""
    # the directory holding this file, which python put first, holds none of the program's
    if sys.path and os.path.realpath(sys.path[0] or os.getcwd()) == _RUN_DIR:
        sys.path_importer_cache.pop(sys.path.pop(0), None)
    # under `-P` or `PYTHONSAFEPATH` python puts no directory at the head of `sys.path`
    if getattr(sys.flags, "safe_path", False):
        head = []
    boot = os.path.join(_RUN_DIR, "boot")
    # the entries of `PYTHONPATH`, the run's `boot` and then the program's own, as python put them on
    # `sys.path`, and what else it holds, the installation's
    given = _BOOT.python_path()
    spelled = set(os.path.normcase(entry) for entry in given)
    rest = [
        entry for entry in sys.path if os.path.normcase(os.path.abspath(entry)) not in spelled
    ]
    inherited = [entry for entry in given if _BOOT._real(entry) != _BOOT._real(boot)]
    # and as they are written, which a python the program starts reads: one that is empty, or
    # relative, is in the directory that python starts in
    written = os.environ["PYTHONPATH"].split(os.pathsep) if given else []
    written = [entry for entry in written if _BOOT._real(entry) != _BOOT._real(boot)]
    os.environ.pop(_BOOT.RUNNER, None)
    path = list(head)
    seen = set(os.path.realpath(entry or os.getcwd()) for entry in path)
    for entry in [*EXTRA_PATHS, *inherited, *ROOTS]:
        real = os.path.realpath(entry or os.getcwd())
        if real not in seen:
            seen.add(real)
            path.append(entry)
    sys.path[:] = path + rest
    os.environ["PYTHONPATH"] = os.pathsep.join([boot, *EXTRA_PATHS, *written, *ROOTS])
    # which holds none of the search paths, one of which can be an installed one: an editable
    # install puts a project's directory among the installed packages'
    _BOOT.INSTALLATION = _BOOT.installation([*EXTRA_PATHS, *inherited, *ROOTS])
    _install_finders()
    # as python's `site` would have searched them, the head not being there yet
    _BOOT.chain([*EXTRA_PATHS, *inherited, *ROOTS, *rest])


def install_in_child():
    """Give a python the program run in place starts its import support, as `_install_in_place`
    gives the program's own: `_by_boot` calls this as python starts, before the python runs what it
    was started for. by's own modules, which the program's import, are found as they are in the
    program, and nothing else of it changes: its `sys.path` is python's, which holds the project's
    search paths where its `PYTHONPATH` puts them, and an exception it does not catch is reported by
    python, which names a `.by` module's frames at its lines already."""
    sys.meta_path.insert(0, _ByFinder())
    _install_finders()
    _measure_child()


# each `.by` and the digest of what it held that `by` could not transpile, with why: said once for
# each, as its module is loaded, and not asked again
_UNTRANSPILABLE = {}
# those of them whose module was loaded, and why said
_SAID = set()


def _held(by_path):
    # the digest of what the file at `by_path` holds, `None` for one that cannot be read, or on an
    # installation with no sha-256, where no digest matches either
    if _SHA256 is None:
        return None
    try:
        with open(by_path, "rb") as handle:
            return _SHA256(handle.read()).hexdigest()
    except OSError:
        return None


def _matches(key, by_path):
    # whether the `.by` at `by_path` is still what the entry `key` was transpiled from
    digests = DIGESTS.get(key)
    return key not in _STALE and digests is not None and _digest_matches(by_path, digests["by"])


def _current_key(by_path):
    """The map's entry for the `.by` of a program run in place at `by_path`, as its module is
    loaded: the one its transpile has, or, for a `.by` saved since, the one `by` transpiles it
    into now."""
    key = _BY_SOURCES[_by_key(by_path)]
    if _matches(key, by_path):
        return key
    return _retranspiled(by_path, key)


def _retranspiled(by_path, key):
    """The entry `by` transpiles the `.by` at `by_path`, saved since `key` was transpiled from it,
    or added since the run started when `key` is `None`, into, added to the map: the module is that
    transpile, at the lines of the `.by` as it is now.

    `by` checks the program with the module as `by run` checks it, and a module the program does
    not check with is not transpiled: `key` is answered, the transpile the module had, now stale,
    and why is said once for what the `.by` holds. `by` is the one that transpiled the program, and
    it checks the program in the environment the run recorded, whatever this one has become.

    Every other module of the map saved since is asked about with this one: `by` checks the
    program once for all of them, and a python started anew for the program, as django's
    autoreloader starts one for each save, loads each of them in turn."""
    real = _by_key(by_path)
    attempt = (real, _held(by_path))
    if _uncompilable(by_path):
        return key
    if attempt not in _UNTRANSPILABLE:
        # each named to `by` as the module was found, which a link out of the project can make
        # another path than the one it is kept under here
        asked, named = [attempt], [by_path]
        if key is not None:
            for other, other_key in list(_BY_SOURCES.items()):
                if (
                    other == real
                    or other_key in _STALE
                    or _matches(other_key, other)
                    or _uncompilable(other)
                ):
                    continue
                saved = (other, _held(other))
                if saved not in _UNTRANSPILABLE:
                    asked.append(saved)
                    named.append(SOURCEMAP[other_key][0])
        _ask_by(asked, named)
        new = _BY_SOURCES.get(real)
        if new is not None and new != key:
            return new
        # one whose source does not parse raises its `SyntaxError` as it is imported
        if _uncompilable(by_path):
            return key
    failure = _UNTRANSPILABLE.get(attempt, "")
    if key is not None:
        _STALE.add(key)
    if attempt in _SAID:
        return key
    _SAID.add(attempt)
    if key is None:
        sys.stderr.write(
            f"note: the program has no transpile of {by_path}, which `by` could not transpile, "
            f"so it is not imported: {failure}\n"
        )
        return None
    sys.stderr.write(
        f"note: {by_path} was saved since the program started, and could not be transpiled "
        f"again, so what was transpiled before runs, and no frame names a line of it: {failure}\n"
    )
    return key


def _ask_by(asked, paths):
    """Have `by` transpile the `.by` modules `asked`, each a path and the digest of what it held,
    named to it as `paths`, as the run transpiled the rest, and add each it transpiled to the map:
    why it transpiled none of the others is kept for what each held."""
    try:
        result = _run_by(["retranspile", _RUN_DIR, *paths])
    except OSError as error:
        answers, failure = None, f"`{BY}` could not be run: {error}"
    else:
        answers, failure = _retranspile_answers(result, len(paths))
    for index, attempt in enumerate(asked):
        answer = answers[index] if answers is not None else None
        if answer is not None and "unparsed" in answer:
            _UNCOMPILABLE[attempt[0]] = answer["unparsed"]
            # why, should the file be saved again before it is imported
            _UNTRANSPILABLE[attempt] = (
                f"{answer['unparsed']['class']}: {answer['unparsed']['message']}"
            )
            continue
        if answer is not None and "key" in answer:
            new = answer["key"]
            SOURCEMAP[new] = (answer["byPath"], answer["lines"])
            DIGESTS[new] = answer["digests"]
            COLUMNS[new] = answer["columns"]
            # the answer tells no functions, so none an earlier transpile told are told of this
            FUNCTIONS.pop(new, None)
            _FUNCTION_TABLES.pop(new, None)
            _BY_MAP[os.path.realpath(new)] = (new, SOURCEMAP[new])
            _BY_SOURCES[_by_key(answer["byPath"])] = new
            _BY_PACKAGES.update(map(_by_key, answer["packages"]))
            continue
        if answer is not None:
            failure = answer["refused"] + "".join("\n  " + line for line in answer["diagnostics"])
        _UNTRANSPILABLE[attempt] = failure


def _added(by_path):
    """Whether the `.by` at `by_path`, which the map has no entry for, is a module of the program:
    one added since the run started, which `by` transpiles as the run transpiled the rest when it
    is one of the project's sources and the program checks with it. A `.by` that is not is left to
    python, which finds no module in it."""
    return _retranspiled(by_path, None) is not None


# each directory the program would import as python's namespace package that `by` was asked about,
# with the basedpython modules below it the map had no entry for then, and whether the checker
# reads it as a package
_DIRECTORIES = {}


def _added_package(directory):
    """Whether the checker reads `directory`, which python would import as a namespace package
    and the run read as none, as a package without an initializer: one holding a basedpython
    module, which a module added since the run started can make it. A directory holding no module
    the map has no entry for is none, as the run read it, and `by` is asked about one only while
    it holds one, again for each set of them."""
    added = _unknown_modules(directory)
    if not added:
        return False
    asked = _DIRECTORIES.get(directory)
    if asked is not None and asked[0] == added:
        return asked[1]
    package = False
    try:
        result = _run_by(["retranspile", _RUN_DIR, directory])
    except OSError:
        pass
    else:
        answers, _ = _retranspile_answers(result, 1)
        package = answers is not None and answers[0].get("package") is True
    _DIRECTORIES[directory] = (added, package)
    if package:
        _BY_PACKAGES.add(directory)
    return package


def _unknown_modules(directory):
    """The basedpython modules and stubs the map has no entry for below `directory`, at any depth,
    as the checker looks for the module that makes a directory a package without an initializer:
    through the directories whose names could be a package's, but for a link to one and a build's
    output, and counting each file named as a module."""
    found = []
    pending = [directory]
    while pending:
        files, directories = _listing(pending.pop())
        found.extend(path for path in files if _by_key(path) not in _BY_SOURCES)
        pending.extend(directories)
    return frozenset(found)


# what `_listing` read of each directory, by its path: the modification time it had, and what it
# held, which is kept for as long as the directory's modification time is that one, as python's
# own finder keeps what it read of a directory. `importlib.invalidate_caches()` forgets it, as it
# has python's finder forget what it read
_LISTINGS = {}


def _listing(directory):
    """The basedpython modules and stubs in `directory`, as the checker counts them, and the
    directories in it the checker looks into for them, as the paths of each."""
    try:
        modified = os.stat(directory).st_mtime
    except OSError:
        return (), ()
    known = _LISTINGS.get(directory)
    if known is not None and known[0] == modified:
        return known[1], known[2]
    files = []
    directories = []
    try:
        names = _BOOT.native.listdir(directory)
    except OSError:
        names = []
    if BUILD_MANIFEST in names:
        names = []
    # a name with a dot in it is a module's only with one of basedpython's suffixes, and a
    # directory's never: only those are looked at, of what can be a directory of python's modules
    for name in [name for name in names if "." not in name or name.endswith((".by", ".byi"))]:
        path = os.path.join(directory, name)
        stem, dot, _ = name.rpartition(".")
        try:
            if dot:
                if stem.isidentifier() and os.path.isfile(path):
                    files.append(path)
            elif name.isidentifier() and stat.S_ISDIR(_BOOT.native.lstat(path).st_mode):
                directories.append(path)
        except OSError:
            continue
    _LISTINGS[directory] = (modified, tuple(files), tuple(directories))
    return _LISTINGS[directory][1], _LISTINGS[directory][2]


def _retranspile_answers(result, count):
    # what `by retranspile` answered for each of the `count` files it was asked about, or why it
    # answered nothing
    returncode, stdout, stderr = result
    lines = stdout.decode("utf-8", "replace").splitlines()
    if len(lines) == count:
        answers = [_from_json(line) for line in lines]
        if None not in answers:
            return answers, None
    stderr = stderr.decode("utf-8", "replace").strip()
    ended = "with no status this python could read" if returncode is None else returncode
    return None, f"`{BY} retranspile` exited {ended}: {stderr}"


class _JsonDocument:
    """How `_json.make_scanner` reads a document: as `json.loads` does by default."""

    strict = True
    object_hook = None
    object_pairs_hook = None
    # read from python 3.15 on
    array_hook = None
    parse_float = float
    parse_int = int
    parse_constant = float


def _from_json(text):
    # the object of the json document `text`, as `json.loads` reads it, or `None` for text that is
    # none
    try:
        value, end = _JSON.make_scanner(_JsonDocument())(text, 0)
    except (StopIteration, ValueError):
        return None
    return value if not text[end:].strip() else None


def _to_json(value):
    # `value`, made of dicts, lists, strings and integers, as a json document
    if isinstance(value, str):
        return _JSON.encode_basestring_ascii(value)
    if isinstance(value, dict):
        return "{" + ", ".join(f"{_to_json(k)}: {_to_json(v)}" for k, v in value.items()) + "}"
    if isinstance(value, (list, tuple)):
        return "[" + ", ".join(map(_to_json, value)) + "]"
    return repr(int(value))


def _run_by(arguments):
    """Run `BY` with `arguments`, its standard input empty, and wait for it to end: its exit
    status, `None` when this python cannot read it, and what it wrote to its standard output and
    standard error.

    It is spawned with the calls `subprocess` spawns a program with, without `subprocess`, which
    imports `threading`, `signal`, `locale` and the rest, whose copies a program run in place would
    otherwise hold two of, or have imported for it in place of its own, and through the
    interpreter's own calls (see `_by_boot.native`) rather than what the program has put in `os`
    and `_thread`. It inherits no descriptor but its standard ones, as `subprocess` closes the rest.
    What it writes to standard error is read on a thread of its own as what it writes to standard
    output is read, so neither pipe fills while the other is waited on."""
    native = _BOOT.native
    read_out, write_out = native.pipe()
    try:
        read_err, write_err = native.pipe()
    except BaseException:
        native.close(read_out)
        native.close(write_out)
        raise
    try:
        child = _spawn([BY, *arguments], write_out, write_err)
    except BaseException:
        native.close(read_out)
        native.close(read_err)
        raise
    finally:
        native.close(write_out)
        native.close(write_err)
    errors = []
    read = native.allocate_lock()
    read.acquire()

    def read_errors():
        try:
            errors.append(_read_all(read_err))
        finally:
            native.close(read_err)
            read.release()

    try:
        try:
            native.start_new_thread(read_errors, ())
        except BaseException:
            native.close(read_err)
            native.close(read_out)
            raise
        try:
            out = _read_all(read_out)
        finally:
            native.close(read_out)
        read.acquire()
    except BaseException:
        # as `subprocess.run` does, on whatever interrupted it
        _end(child)
        _waited(child)
        raise
    return _waited(child), out, errors[0] if errors else b""


def _spawn(arguments, write_out, write_err):
    # `arguments` started, its standard output and standard error the pipes `write_out` and
    # `write_err`, and its standard input empty, as `_run_by` starts `by`: its process id, or on
    # windows its handle
    if os.name == "nt":
        return _spawn_windows(arguments, write_out, write_err)
    import errno

    native = _BOOT.native
    standard = [
        (native.POSIX_SPAWN_OPEN, 0, os.devnull, os.O_RDONLY, 0),
        (native.POSIX_SPAWN_DUP2, write_out, 1),
        (native.POSIX_SPAWN_DUP2, write_err, 2),
    ]
    # the environment this process has, `os.putenv`'s among it, as `subprocess` passes it on,
    # which `posix_spawn` takes from python 3.13 on, and before it the program's `os.environ`
    environment = None if sys.version_info >= (3, 13) else os.environ
    # every descriptor past the standard ones closed in the program started, as `subprocess` closes
    # them: in one action where python has it, and otherwise each the program would inherit
    if hasattr(native, "POSIX_SPAWN_CLOSEFROM"):
        return native.posix_spawn(
            arguments[0],
            arguments,
            environment,
            file_actions=[*standard, (native.POSIX_SPAWN_CLOSEFROM, 3)],
        )
    listed = None
    while True:
        closing = _inheritable_descriptors()
        try:
            return native.posix_spawn(
                arguments[0],
                arguments,
                environment,
                file_actions=[*standard, *((native.POSIX_SPAWN_CLOSE, fd) for fd in closing)],
            )
        except OSError as error:
            # one of them was closed after they were listed, by another of the program's threads
            # or a signal's handler, which `posix_spawn` refuses to close again: listed anew, until
            # the listing is one it refused already, which listing again cannot change
            if error.errno != errno.EBADF or closing == listed:
                raise
            listed = closing


def _inheritable_descriptors():
    # the descriptors past the standard ones that a program this process starts would inherit,
    # which `subprocess` closes in it: those `/dev/fd` lists, or every one there can be where it
    # lists none, as many as `subprocess` takes there can be where the system does not say
    native = _BOOT.native
    try:
        found = [int(name) for name in native.listdir("/dev/fd") if name.isdigit()]
    except OSError:
        try:
            most = native.sysconf("SC_OPEN_MAX")
        except (OSError, ValueError):
            most = -1
        found = range(3, most if most > 0 else 256)
    inheritable = []
    for fd in found:
        if fd < 3:
            continue
        try:
            if native.get_inheritable(fd):
                inheritable.append(fd)
        except OSError:
            continue
    return inheritable


def _end(child):
    # end the process `_spawn` started, which may have ended already
    try:
        if os.name == "nt":
            import _winapi

            _winapi.TerminateProcess(child, 1)
        else:
            import _signal

            _BOOT.native.kill(child, _signal.SIGKILL)
    except OSError:
        pass


def _waited(child):
    # the exit status of the process `_spawn` started once it has ended, `None` when this python
    # cannot read it: another reaped it, as a handler of `SIGCHLD` can
    if os.name == "nt":
        import _winapi

        try:
            _winapi.WaitForSingleObject(child, _winapi.INFINITE)
            return _winapi.GetExitCodeProcess(child)
        finally:
            _winapi.CloseHandle(child)
    native = _BOOT.native
    try:
        return native.waitstatus_to_exitcode(native.waitpid(child, 0)[1])
    except ChildProcessError:
        return None


def _read_all(fd):
    # what the pipe `fd` holds until its writers close it
    chunks = []
    while True:
        chunk = _BOOT.native.read(fd, 65536)
        if not chunk:
            return b"".join(chunks)
        chunks.append(chunk)


def _spawn_windows(arguments, write_out, write_err):
    """Start `arguments` on windows as `subprocess` does, its standard output and standard error
    the pipes `write_out` and `write_err` and its standard input empty, and the handle of the
    process. It inherits those three handles, and no other."""
    import _winapi
    import msvcrt

    native = _BOOT.native
    process = _winapi.GetCurrentProcess()
    handles = []
    try:
        empty = native.open(os.devnull, os.O_RDONLY)
        try:
            for fd in (empty, write_out, write_err):
                handles.append(
                    _winapi.DuplicateHandle(
                        process, msvcrt.get_osfhandle(fd), process, 0, 1, _winapi.DUPLICATE_SAME_ACCESS
                    )
                )
        finally:
            native.close(empty)
        child, thread, _, _ = _winapi.CreateProcess(
            None, _command_line(arguments), None, None, True, 0, None, None, _StartupInfo(*handles)
        )
    finally:
        for handle in handles:
            _winapi.CloseHandle(handle)
    _winapi.CloseHandle(thread)
    return child


class _StartupInfo:
    """What `_winapi.CreateProcess` reads of how to start a process: as `subprocess.STARTUPINFO`,
    with its standard handles, and those the only ones it inherits."""

    def __init__(self, stdin, stdout, stderr):
        import _winapi

        self.dwFlags = _winapi.STARTF_USESTDHANDLES
        self.hStdInput = stdin
        self.hStdOutput = stdout
        self.hStdError = stderr
        self.wShowWindow = 0
        self.lpAttributeList = {"handle_list": [stdin, stdout, stderr]}


def _command_line(arguments):
    """`arguments` as the command line of a windows process, which the program splits back into
    them, quoted as `subprocess.list2cmdline` quotes them: the rules of the C runtime."""
    line = []
    for argument in arguments:
        backslashes = []
        if line:
            line.append(" ")
        quoted = " " in argument or "\t" in argument or not argument
        if quoted:
            line.append('"')
        for character in argument:
            if character == "\\":
                backslashes.append(character)
            elif character == '"':
                line.append("\\" * len(backslashes) * 2)
                backslashes = []
                line.append('\\"')
            else:
                if backslashes:
                    line.extend(backslashes)
                    backslashes = []
                line.append(character)
        if backslashes:
            line.extend(backslashes)
        if quoted:
            line.extend(backslashes)
            line.append('"')
    return "".join(line)


def _entry_spec(module):
    """The spec whose code `by run <module>` should execute.

    A package is run through its `__main__` submodule, the way `python -m` does:
    the package's own `__init__` is what an *import* of it runs, and running that
    instead would execute the wrong file and never reach the program.
    """
    spec = _find_spec(module)
    if spec is None:
        raise ImportError("No module named " + repr(module), name=module)
    if spec.submodule_search_locations is not None:
        module = module + ".__main__"
        try:
            spec = _find_spec(module)
        except ImportError as exc:
            raise ImportError(
                repr(module) + " is a package and cannot be directly executed", name=module
            ) from exc
        if spec is None:
            raise ImportError(
                repr(module) + " is a package and cannot be directly executed", name=module
            )
    if spec.loader is None:
        raise ImportError("module " + repr(module) + " has no loader", name=module)
    return module, spec


def _find_spec(name):
    """The spec `importlib.util.find_spec` answers for the module `name`, which is not imported
    yet: found where python would import it from, its package imported first."""
    parent = name.rpartition(".")[0]
    path = None
    if parent:
        package = __import__(parent, fromlist=["__path__"])
        path = getattr(package, "__path__", None)
        if path is None:
            raise ModuleNotFoundError(
                f"__path__ attribute not found on {parent!r} while trying to find {name!r}",
                name=name,
            )
    return _bootstrap._find_spec(name, path)


def _script_main(names):
    """A new `__main__` module holding what the interpreter puts in a script's namespace before
    the script runs, given `names`, the names it put in one: the builtins, as the `builtins`
    module, and an empty `__annotations__` on the pythons that put one there."""
    main_module = type(sys)("__main__")
    main_module.__builtins__ = builtins
    if "__annotations__" in names:
        main_module.__annotations__ = {}
    return main_module


def _run_as_main(module, profiler=None):
    """Run `module` as `__main__`, with `.by` paths for `__file__` and `argv[0]`,
    measured by `profiler` from its first line when there is one.

    `runpy.run_module` would run it too, but sets `sys.argv[0]` itself, on the way in.
    Its few lines are spelled out here instead, which is the only place `sys.argv[0]`
    can be the `.by`.
    """
    module, spec = _entry_spec(module)
    code = spec.loader.get_code(module)
    if code is None:
        raise ImportError("module " + repr(module) + " has no code to run", name=module)
    by_path = spec.origin
    sys.argv[0] = by_path
    main_module = _script_main(_SCRIPT_NAMES)
    main_module.__file__ = by_path
    main_module.__loader__ = spec.loader
    main_module.__package__ = spec.parent
    # the real spec, which is what `runpy` puts here too. it has to name the
    # module rather than be left unset: `multiprocessing`'s spawn start method —
    # the default on macos and windows — reads `__spec__.name` to tell the child
    # what to re-import, and falls back to running `__file__` as a *path* when
    # there is none. that path is now the `.by`, which python cannot compile, so
    # leaving this unset broke every spawned child
    main_module.__spec__ = spec
    sys.modules["__main__"] = main_module
    if profiler is not None:
        # here rather than before the module was found, so the profile is the
        # program's and not the runner's search for it
        _measure(profiler)
    exec(code, main_module.__dict__)


def _script_module(loader, file, argv0):
    """The `__main__` of a script python runs: `file`, the path to it as it was typed, made
    absolute, for `__file__`, `loader` for `__loader__`, and `argv0` for `argv[0]`."""
    sys.argv[0] = argv0
    main_module = _script_main(_SCRIPT_NAMES)
    main_module.__file__ = file
    if sys.version_info < (3, 15):
        main_module.__cached__ = None
    main_module.__loader__ = loader
    sys.modules["__main__"] = main_module
    return main_module


def _run_script(origin, file, argv0, profiler=None):
    """Run the project's file at `origin` as python runs a script: as `__main__` in no package,
    with its own directory at the head of `sys.path` already, `file`, the path to it as it was
    typed, made absolute, for `__file__`, and `argv0` for `argv[0]`, measured by `profiler` from
    its first line when there is one. a `.by` is its transpile, compiled at its lines, and a
    `.py` its own text, compiled under `file`, as python compiles a script."""
    key = _BY_SOURCES.get(_by_key(origin))
    if key is None:
        loader = _bootstrap_external.SourceFileLoader("__main__", file)
        main_module = _script_module(loader, file, argv0)
        with open(origin, "rb") as handle:
            code = _compiled(handle.read(), file)
    else:
        loader = _ByModuleLoader("__main__", file)
        main_module = _script_module(loader, file, argv0)
        code = loader.get_code("__main__")
    if profiler is not None:
        _measure(profiler)
    exec(code, main_module.__dict__)


# where each python the program starts writes what it measured, beside what the program's own
# python measured, and the coverage.py configuration file the program's own python read, empty
# for none: set in the program's environment under `by run --coverage`, which every python it
# starts inherits, as coverage.py's own measuring of subprocesses has them inherit
# `COVERAGE_PROCESS_START`
_COVERAGE_INTO = "_BY_COVERAGE"
_COVERAGE_CONFIG = "_BY_COVERAGE_CONFIG"
# whether the configuration asks for the processes `multiprocessing` starts to be measured
# (see `_measure_processes`), and the processes that have written what they measured
_MEASURES_PROCESSES = False
_WROTE = set()


def _start_coverage(report):
    """Measure the program with coverage.py, and write what ran to `report` once the
    program has ended: after its other threads and its own `atexit` handlers, which
    python runs before the ones registered ahead of them. Every python the program starts
    that imports its modules is measured too (see `_measure_child`), and writes what it ran
    beside `report`."""
    # started `_on_installation`, so what it imports as it starts is the installation's too, and
    # kept in `sys.modules`, with all it imported: coverage.py imports itself by name as it runs and
    # as it reports, as the plugin does, and measures the program's threads through the
    # `threading` the program imports
    measurement = _on_installation(_coverage_started)
    if measurement is None:
        sys.stderr.write(
            "error: `by run --coverage` measures with coverage.py, which "
            f"{sys.executable} cannot import\n"
            "  install it into that environment: `uv add --dev coverage`, or "
            f"`{sys.executable} -m pip install coverage`\n"
        )
        sys.exit(2)
    os.environ[_COVERAGE_INTO] = os.path.dirname(report)
    os.environ[_COVERAGE_CONFIG] = measurement.config.config_file or ""
    if _MEASURES_PROCESSES:
        _measure_processes(measurement, os.path.dirname(report))
    atexit.register(_write_coverage, measurement, report, os.getpid())


def _measure_child():
    """Measure a python the program started, as the program is measured, when the program is:
    with the coverage.py configuration the program read, and what ran written beside what the
    program ran once this python has ended. One that cannot import coverage.py says so there,
    for `by run` to note."""
    into = os.environ.get(_COVERAGE_INTO)
    if not into:
        return
    config = os.environ.get(_COVERAGE_CONFIG) or False
    measurement = _on_installation(lambda: _coverage_started(config))
    report = _beside(into)
    if measurement is None:
        _write_measured(report, {"files": {}, "unmeasured": sys.executable})
        return
    if _MEASURES_PROCESSES:
        _measure_processes(measurement, into)
    atexit.register(_write_coverage, measurement, report, os.getpid())


def _measure_processes(measurement, into):
    """Write what a process `multiprocessing` starts measured beside what the program measured,
    as its run ends, as coverage.py's `concurrency = multiprocessing` has it written: a process
    forked off one that is measured goes on measuring with it, and ends without running its
    `atexit` handlers. coverage.py's own starts a second measurement in each such process,
    which writes a data file of its own and leaves the first one paused, so the configuration
    asks for it here and coverage.py is not asked (see `_coverage_started`). A process that is
    a python of its own, as the spawn and forkserver methods start, is measured as every python
    the program starts is."""
    process = _on_installation(_process_class)
    bootstrap = process._bootstrap

    def _bootstrap(self, *args, **kwargs):
        try:
            return bootstrap(self, *args, **kwargs)
        finally:
            _write_coverage(measurement, _beside(into), os.getpid())

    process._bootstrap = _bootstrap


def _process_class():
    import multiprocessing.process

    return multiprocessing.process.BaseProcess


def _beside(into):
    # a file of its own in the directory `into`, for a python whose process id may be one an
    # earlier python had
    return os.path.join(into, f"{os.getpid()}-{os.urandom(8).hex()}.json")


def _write_measured(report, measured):
    # whole or not at all, for a python that ends as it writes
    written = report + ".part"
    try:
        with open(written, "w", encoding="utf-8") as handle:
            handle.write(_to_json(measured))
        os.replace(written, report)
    except FileNotFoundError:
        # a python that outlived `by run`, which took the directory with it as it reported what
        # the program ran
        if os.path.isdir(os.path.dirname(report)):
            raise


def _coverage_started(config_file=True):
    """coverage.py measuring the program, started with the configuration `config_file` names as
    coverage.py's own `config_file` does, or `None` when it cannot be imported."""
    try:
        import coverage
        import warnings

        # what the report is read with, imported now so that what it imports is the
        # installation's too
        import coverage.python
        from coverage.exceptions import CoverageWarning
    except ImportError:
        return None

    # the project's coverage configuration names the project's files, which is what every
    # module runs as, and is read, and its relative paths resolved, in the directory the program
    # runs in, as coverage.py reads it. no data file: what was measured is read back below, and a
    # `.coverage` left in the directory the program ran in would be a second, unmapped report of it
    measurement = coverage.Coverage(data_file=None, config_file=config_file)
    measurement.set_option(
        "run:plugins", [*measurement.get_option("run:plugins"), "_by_coverage_plugin"]
    )
    global _MEASURES_PROCESSES
    concurrency = measurement.get_option("run:concurrency") or []
    _MEASURES_PROCESSES = "multiprocessing" in concurrency
    if _MEASURES_PROCESSES:
        measurement.set_option(
            "run:concurrency", [kind for kind in concurrency if kind != "multiprocessing"]
        )
    with warnings.catch_warnings():
        # a core that runs no plugin's tracer says so, and the plugin traces nothing: it only
        # lists the `.by` files, which coverage.py asks it for whatever the core
        warnings.filterwarnings(
            "ignore",
            message=r"Plugin file tracers \(_by_coverage_plugin\._ByModules\) aren't supported",
            category=CoverageWarning,
        )
        measurement.start()
    return measurement


def _analysed(measurement, filename):
    """The statements of `filename` and those of them that ran, as coverage.py counts
    them, or `None` for a file coverage.py cannot read as python."""
    try:
        _, statements, _, missing, _ = measurement.analysis2(filename)
    except Exception:
        # a file python ran that has no python source to read: code compiled from a
        # string under a made-up filename, which coverage.py's own report skips too
        return None
    return statements, sorted(set(statements) - set(missing))


def _generated_analysis(measurement, filename, lines):
    """The statements of the generated `.py` at `filename` and those of them `lines`
    ran, as coverage.py's report reads them: each line that ran is put on the
    statement it is part of. `None` when coverage.py cannot read the file."""
    from coverage.exceptions import NoSource
    from coverage.python import PythonFileReporter

    try:
        reporter = PythonFileReporter(filename, measurement)
        statements = reporter.lines()
    except NoSource:
        return None
    return statements, reporter.translate_lines(lines) & statements


def _write_coverage(measurement, report, measuring):
    """What ran, with every line of a transpiled module moved to its `.by` line, written to
    `report` by the python whose process id is `measuring`, and beside it by a python forked from
    that one, which measured what that one ran before it forked as well.

    coverage.py records a module by the filename and lines of its code objects. one
    `_by_code` compiled is already the `.by` with its lines, and one compiled at the
    lines of its python — the transpile of a `.by` saved since, which `by` could not
    transpile again — is its transpile with its own.
    either way the statements are the generated python's, so each module's lines are
    put back on its `.py`, analysed there, and only then moved through the sourcemap
    to the `.by`. a `.by` line is covered when any statement written for it ran.

    every other file is reported as coverage.py measured it, and `by run` leaves out
    what is by's own once the run ends.
    """
    if os.getpid() in _WROTE:
        return
    _WROTE.add(os.getpid())
    measurement.stop()
    data = measurement.get_data()
    ran = {}
    files = {}
    for measured in data.measured_files():
        real = _by_key(measured)
        lines = data.lines(measured) or []
        if real in _BY_SOURCES:
            key = _BY_SOURCES[real]
            by_lines = set(lines)
            generated = _line_table(key)
            ran.setdefault(key, set()).update(
                index + 1
                for index, line in enumerate(generated)
                if line is not None and line + 1 in by_lines
            )
        elif real in _BY_MAP:
            ran.setdefault(_BY_MAP[real][0], set()).update(lines)
        else:
            analysed = _analysed(measurement, measured)
            if analysed is not None:
                files[measured] = {"statements": analysed[0], "executed": analysed[1]}
    for key, lines in ran.items():
        by_path = SOURCEMAP[key][0]
        if not _is_current(key, by_path):
            # its `.by` was saved over during the run, so no line of it is the line
            # this ran as
            continue
        generated = _line_table(key)
        analysed = _generated_analysis(measurement, key, lines)
        if analysed is None:
            continue
        statements, executed = (
            {
                generated[number - 1] + 1
                for number in numbers
                if 0 < number <= len(generated) and generated[number - 1] is not None
            }
            for numbers in analysed
        )
        entry = files.setdefault(by_path, {"statements": [], "executed": []})
        entry["statements"] = sorted(statements.union(entry["statements"]))
        entry["executed"] = sorted(executed.union(entry["executed"]))
    if os.getpid() != measuring:
        report = _beside(os.path.dirname(report))
    _write_measured(report, {"files": files})


def _start_profile(snapshot):
    """A profiler for the program, which writes what it measured to `snapshot` once
    the program has ended: after its other threads and its own `atexit` handlers,
    which python runs before the ones registered ahead of them."""
    global _PROFILING, _TRANSPILER_WRITTEN
    # `ast` and `pathlib`, which the profile is written with, are imported now too: by then
    # `sys.modules` holds what the program imported, which can be a module of the project's
    _PROFILING = dict(zip(("ast", "cProfile", "pathlib"), _privately("ast", "cProfile", "pathlib")))
    _TRANSPILER_WRITTEN = {}
    profiler = _PROFILING["cProfile"].Profile()
    atexit.register(_write_profile, profiler, snapshot)
    # registered after it, so it runs before it: python calls it, where no frame of the
    # runner's can be measured calling it, and the profile has ended by the time the runner
    # writes it
    atexit.register(profiler.disable)
    return profiler


def _measure(profiler):
    """Measure the program with `profiler` from here on, which the excepthook pauses while it
    prints a traceback."""
    global _PROFILER
    _PROFILER = profiler
    profiler.enable()


def _summed(left, right):
    """Two measurements of one function added up, as `pstats` adds two profiles: the
    call counts and times, and for a function's own row the callers after them, each
    caller's added up the same way."""
    counts = tuple(a + b for a, b in zip(left[:4], right[:4]))
    if len(left) == 4:
        return counts
    callers = dict(left[4])
    for caller, timing in right[4].items():
        callers[caller] = _summed(callers[caller], timing) if caller in callers else timing
    return (*counts, callers)


def _apportioned(count, shares):
    """`count` calls shared out by `shares`, which add up to 1, in whole calls that add up
    to `count`: each its share rounded down, and the calls left over to the largest
    remainders."""
    exact = {key: count * share for key, share in shares.items()}
    whole = {key: int(value) for key, value in exact.items()}
    left = count - sum(whole.values())
    for key in sorted(exact, key=lambda key: exact[key] - whole[key], reverse=True)[:left]:
        whole[key] += 1
    return whole


def _without_machinery(stats, machinery):
    """`stats`, a `pstats` table, without the functions `machinery` names: by's own, which
    the program called without knowing it — the loader the runner puts on each `.by`
    module, and pytest's plugin.

    A function taken out is folded into the functions that called it: its own time is
    spent in them, and what it called they call — python's import machinery calls
    python's own finder, as it does under `python main.py`, where the runner's finder in
    front of it called it. `pstats` keeps one total for each caller of
    a function rather than one for each call, so a function called from two places is
    shared between them by how often each called it. The functions nearest the program go
    first, so a chain of by's functions under one of the program's folds into it whole.

    A function of by's that nothing measured called — one python called on its own, as it
    calls the excepthook — leaves with what it called: those calls are taken off each
    function it called, and a function called from nowhere else leaves with it.
    """
    rows = {key: [*row[:4], dict(row[4])] for key, row in stats.items()}
    callees = {key: set() for key in rows}
    for key, row in rows.items():
        for caller in row[4]:
            callees[caller].add(key)
    pending = [key for key in rows if key in machinery]

    def drop(key, timing):
        # the calls `timing` counts are taken off `key`, which leaves with them when they
        # were all it was called for
        row = rows[key]
        row[0] -= timing[1]
        row[1] -= timing[0]
        row[2] -= timing[2]
        row[3] -= timing[3]
        if row[1] > 0 or row[4]:
            return
        del rows[key]
        if key in pending:
            pending.remove(key)
        for callee in callees.pop(key):
            if callee in rows:
                drop(callee, rows[callee][4].pop(key))

    while pending:
        key = next(
            (
                key
                for key in pending
                if not any(caller in pending and caller != key for caller in rows[key][4])
            ),
            pending[0],
        )
        pending.remove(key)
        _, _, inline, _, callers = rows.pop(key)
        callers.pop(key, None)
        called = callees.pop(key)
        called.discard(key)
        outgoing = {callee: rows[callee][4].pop(key) for callee in called if callee in rows}
        for caller in callers:
            callees[caller].discard(key)
        if not callers:
            for callee, timing in outgoing.items():
                drop(callee, timing)
            continue
        calls = sum(timing[0] for timing in callers.values())
        shares = {
            caller: timing[0] / calls if calls else 1 / len(callers)
            for caller, timing in callers.items()
        }
        for caller, share in shares.items():
            rows[caller][2] += inline * share
        for callee, (count, primitive, inline_time, total_time) in outgoing.items():
            counts = _apportioned(count, shares)
            primitives = _apportioned(primitive, shares)
            for caller, share in shares.items():
                part = (counts[caller], primitives[caller], inline_time * share, total_time * share)
                had = rows[callee][4].get(caller)
                rows[callee][4][caller] = part if had is None else _summed(had, part)
                callees[caller].add(callee)
    return {key: (*row[:4], row[4]) for key, row in rows.items()}


def _write_profile(profiler, snapshot):
    """What `profiler` measured, as the `pstats` file `cProfile` writes, with every
    function of a transpiled module named by the `.by` and line it was written at.

    A function is the file, first line and name of its code object. One `_by_code`
    compiled is the `.by` already; one compiled at the lines of its python — the
    transpile of a `.by` saved since, which `by` could not transpile again — is its
    transpile, at the generated python's lines, and moves to its `.by` here. The two can
    then name one function, and are added up as one. A line the transpiler wrote on its
    own has no `.by` line, and is line 0.

    The runtime's own code is the exception: a helper the transpiler wrote into a
    module, and one in a copy of the runtime written beside a package's modules, are
    `<by runtime>` at the line of `_by_runtime.py` they are, under their own names, so a
    helper is one function wherever it ran from, and two helpers of one name are two.

    By's own functions are not in it: see `_without_machinery`.
    """
    located = {}
    parsed = {}

    def function(code):
        # a builtin is its name, as `cProfile` keys it
        if isinstance(code, str):
            return ("~", 0, code)
        if id(code) not in located:
            filename, line, name = code.co_filename, code.co_firstlineno, code.co_name
            written = _TRANSPILER_WRITTEN.get(id(code))
            if written is not None and written[0] is code:
                # moved to the `.by`, where it has no line: the transpile's line says what
                # it is
                _, filename, line = written
            runtime_line = _runtime_line(filename, line, name, parsed)
            real = os.path.realpath(filename)
            if runtime_line is not None:
                located[id(code)] = (_RUNTIME_FILE, runtime_line, name)
            elif real in _BY_MAP:
                path, line = project_location(filename, line)
                located[id(code)] = (path, line or 0, name)
            else:
                located[id(code)] = (filename, line, name)
        return located[id(code)]

    # what `cProfile.Profile.create_stats` makes of the entries, keyed as above rather than
    # by each code object's own file, line and name, under which two functions can collide
    entries = profiler.getstats()
    stats = {}
    for entry in entries:
        key = function(entry.code)
        row = (
            entry.callcount - entry.reccallcount,
            entry.callcount,
            entry.inlinetime,
            entry.totaltime,
            {},
        )
        stats[key] = _summed(stats[key], row) if key in stats else row
    for entry in entries:
        caller = function(entry.code)
        for call in entry.calls or ():
            callee = function(call.code)
            if callee not in stats:
                continue
            timing = (
                call.callcount,
                call.callcount - call.reccallcount,
                call.inlinetime,
                call.totaltime,
            )
            callers = stats[callee][4]
            callers[caller] = _summed(callers[caller], timing) if caller in callers else timing
    stats = _without_machinery(
        stats, {key for key in stats if os.path.realpath(key[0]) in _MACHINERY}
    )
    with open(snapshot, "wb") as handle:
        marshal.dump(stats, handle)


def _runtime_line(path, line, name, parsed):
    """The line of `_by_runtime.py`, as `by` writes it, that the code named `name` starting
    at `line` of the file at `path` is, when it is the runtime's: in the run directory's copy
    of the runtime, or in one of the runtime's definitions the transpiler wrote into a module.
    `None` for any other code. `parsed` keeps each module's top-level statements once read."""
    ast = _PROFILING["ast"]
    pathlib = _PROFILING["pathlib"]

    real = os.path.realpath(path)
    # `is_relative_to` rather than `os.path.commonpath`, which raises for a path on another
    # drive than the run directory's
    if os.path.basename(real) == "_by_runtime.py" and pathlib.PurePath(real).is_relative_to(
        _RUN_DIR
    ):
        return line
    entry = _BY_MAP.get(real)
    # a module's own code starts at its first line, which can be a definition of the
    # runtime's, and is the module's all the same
    if entry is None or not line or name == "<module>":
        return None
    lines = _line_table(entry[0])
    if real not in parsed:
        with open(real, "rb") as handle:
            parsed[real] = ast.parse(handle.read()).body
    statements = parsed[real]

    def start(stmt):
        return min([stmt.lineno, *(d.lineno for d in getattr(stmt, "decorator_list", ()))])

    def written(stmt):
        first = start(stmt)
        return not (0 < first <= len(lines) and lines[first - 1] is not None)

    def bound(stmt):
        if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            return [stmt.name]
        if isinstance(stmt, ast.Assign):
            return [target.id for target in stmt.targets if isinstance(target, ast.Name)]
        if isinstance(stmt, ast.AnnAssign) and isinstance(stmt.target, ast.Name):
            return [stmt.target.id]
        if isinstance(stmt, (ast.Import, ast.ImportFrom)):
            return [alias.asname or alias.name.split(".")[0] for alias in stmt.names]
        return []

    index = next(
        (
            index
            for index, stmt in enumerate(statements)
            if start(stmt) <= line <= stmt.end_lineno
        ),
        None,
    )
    if index is None:
        return None
    # a statement that binds nothing is part of the definition before it, as `runtime.rs`
    # slices the runtime into definitions
    while index > 0 and not bound(statements[index]) and written(statements[index]):
        index -= 1
    stmt = statements[index]
    if not written(stmt):
        return None
    for name in bound(stmt):
        if name in _RUNTIME_LINES:
            return _RUNTIME_LINES[name] + line - start(stmt)
    return None

def main():
    sys.excepthook = _excepthook
    sys.meta_path.insert(0, _ByFinder())
    # `by run --coverage` and `--profile` name where to write what was measured in
    # front of the module, where no module name can be. `--script` names the file run by
    # its path in the module's place, with its `__file__` and `argv[0]` after it, and the
    # program's arguments after those
    written = {}
    # each of the project's directories at the head of `sys.path`, in order
    search_path = []
    while sys.argv[1] in ("--coverage", "--profile", "--path"):
        if sys.argv[1] == "--path":
            search_path.append(sys.argv[2])
        else:
            written[sys.argv[1]] = sys.argv[2]
        del sys.argv[1:3]
    _install_in_place(search_path)
    script = None
    if sys.argv[1] == "--script":
        script, script_file, script_argv0 = sys.argv[2:5]
        del sys.argv[1:5]
    else:
        module = sys.argv[1]
        sys.argv = sys.argv[1:]
    if "--coverage" in written:
        _start_coverage(written["--coverage"])
    profiler = None
    if "--profile" in written:
        profiler = _start_profile(written["--profile"])
    # nothing here catches what the program raises. an exception it does not catch leaves
    # the interpreter as it leaves `python main.py`: python reports it through the
    # excepthook above and exits 1. a debugger watching for an exception the program did not
    # catch then sees the program's own, with the program's frames on top, where catching
    # it here had it see a `SystemExit` the runner raised in a frame of its own
    if script is None:
        _run_as_main(module, profiler)
    else:
        _run_script(script, script_file, script_argv0, profiler)


if _RUN_AS_SCRIPT:
    main()
"#;

// ── helpers ──────────────────────────────────────────────────────────────────

/// every source under `root` the compiler can lower
///
/// it lowers the `.by` *and* the `.py` ast — one lowering, told apart by
/// [`by_irbuild::Language`]. only the commands that *write beside* a source
/// ([`cmd_transpile`]) are `.by`-only, because a `.py` there would be its own
/// output
fn compilable_files(root: &Path) -> Vec<PathBuf> {
    source_files(root, &["by", "py"])
}

/// Check every file, render diagnostics, then for each non-blocked file call
/// `consume` with the transpiled Python. Answers the exit status the command
/// ends with: a failure when something was reported, and an internal error when
/// that was `by` itself panicking, the way `by check` tells the two apart
///
/// The deciding is [`by_stage::emit::check_and_transpile`], and only the
/// **rendering** is here. That is the whole difference between the two callers
/// of it: a command prints diagnostics for a person to read, and the language
/// server hands them back as data for an editor to draw. Two copies of the
/// deciding would be two answers to "what does this project transpile to", and
/// the one thing a re-stage has to promise is that its bytes are the bytes the
/// build wrote.
#[expect(clippy::print_stderr)]
fn render_check_and_transpile(
    db: &ProjectDatabase,
    handles: &[(PathBuf, ruff_db::files::File)],
    format: OutputFormat,
    emit: &mut Emit<'_>,
    consume: impl FnMut(&Transpiled<'_>) -> anyhow::Result<()>,
) -> anyhow::Result<ExitStatus> {
    let emitted = by_stage::emit::check_and_transpile(db, handles, emit, consume)?;
    if !emitted.diagnostics.is_empty() {
        render_diagnostics_as(format, db, &emitted.diagnostics)?;
    }
    if format.is_human_readable() && !emitted.left_out.is_empty() {
        eprintln!("not built, as `by check` reports an error in each and no wheel ships it:");
        for source in &emitted.left_out {
            eprintln!("  {}", source.display());
        }
    }
    Ok(transpile_status(&emitted))
}

/// the exit status a transpile of the project ends its command with: a failure when
/// something was reported, and an internal error when that was `by` itself panicking, the
/// way `by check` tells the two apart
fn transpile_status(emitted: &Emitted) -> ExitStatus {
    if emitted.ok {
        ExitStatus::Success
    } else if emitted.diagnostics.iter().any(|d| d.severity().is_fatal()) {
        ExitStatus::InternalError
    } else {
        ExitStatus::Failure
    }
}

/// what the check of `file` reports, but the diagnostics a baseline suppresses, which `by check`
/// does not show either. the project's own transpile leaves them out the same way, in
/// [`by_stage::emit::check_and_transpile`]
fn reported_by_check(db: &ProjectDatabase, file: ruff_db::files::File) -> Vec<Diagnostic> {
    let mut diagnostics = db.check_file(file);
    retain_visible_diagnostics(&mut diagnostics);
    diagnostics
}

/// [`render_diagnostics_as`] in the full format, which every command but
/// `build` and `compile` prints its diagnostics in.
fn render_diagnostics(db: &ProjectDatabase, diagnostics: &[Diagnostic]) -> anyhow::Result<()> {
    render_diagnostics_as(OutputFormat::Full, db, diagnostics)
}

/// Render diagnostics to stderr in `format`, as `by check` renders it. The
/// transpiled output goes to stdout, so diagnostics belong on stderr to keep
/// the two streams separable.
///
/// The count is a sentence for a person, so a format made for a program goes
/// without it, as `by check`'s does.
#[allow(clippy::print_stderr)]
fn render_diagnostics_as(
    format: OutputFormat,
    db: &ProjectDatabase,
    diagnostics: &[Diagnostic],
) -> anyhow::Result<()> {
    use std::io::Write as _;

    let display_config = DisplayDiagnosticConfig::new(ProgramIdentity::BASEDPYTHON)
        .color(colored::control::SHOULD_COLORIZE.should_colorize())
        .context(0);
    let mut stderr = std::io::stderr().lock();
    write!(
        stderr,
        "{}",
        format.display(db, &display_config, diagnostics)
    )?;
    if !format.is_human_readable() {
        return Ok(());
    }
    write_diagnostic_count(&mut stderr, diagnostics.len())
}

/// where a command that reports in several steps sends its diagnostics. a format for a person
/// shows what each step found as the step ends, with its count, and a format for a program gets
/// every diagnostic of the run in one document once the command is done: a gitlab report, a
/// sarif log and a junit report each hold all of a run's diagnostics, and two written one after
/// the other are not one
///
/// what is held is shown when this is dropped, so a command that gives up with an error shows
/// what it found before the error, as a format for a person does
struct Reports<'db> {
    db: &'db ProjectDatabase,
    format: OutputFormat,
    held: Vec<Diagnostic>,
}

impl<'db> Reports<'db> {
    fn new(db: &'db ProjectDatabase, format: OutputFormat) -> Self {
        Self {
            db,
            format,
            held: Vec::new(),
        }
    }

    /// what one step found, each diagnostic naming its file by this database's handle
    fn report(&mut self, diagnostics: Vec<Diagnostic>) -> anyhow::Result<()> {
        if !self.format.is_human_readable() {
            self.held.extend(diagnostics);
        } else if !diagnostics.is_empty() {
            render_diagnostics_as(self.format, self.db, &diagnostics)?;
        }
        Ok(())
    }

    /// what `found_in`, another database over the same files, found, naming each file by this
    /// database's handle for it. a handle is an index into the database that made it, so read
    /// through another it names whatever file that one gave the same index
    fn moved_from(
        &self,
        found_in: &ProjectDatabase,
        mut diagnostics: Vec<Diagnostic>,
    ) -> anyhow::Result<Vec<Diagnostic>> {
        if std::ptr::eq(found_in, self.db) {
            return Ok(diagnostics);
        }
        let move_all = |annotations: &mut dyn Iterator<Item = &mut Annotation>| {
            for annotation in annotations {
                let span = annotation.get_span();
                if let UnifiedFile::Ty(file) = span.file() {
                    let moved = self.same_file(found_in, *file)?;
                    annotation.set_span(Span::from(moved).with_optional_range(span.range()));
                }
            }
            anyhow::Ok(())
        };
        for diagnostic in &mut diagnostics {
            move_all(&mut diagnostic.annotations_mut())?;
            for sub in diagnostic.sub_diagnostics_mut() {
                move_all(&mut sub.annotations_mut())?;
            }
        }
        Ok(diagnostics)
    }

    /// this database's handle for `found_in`'s `file`. a static resource's rendering is no file
    /// on disk, and is found as the rendering of the same document
    fn same_file(
        &self,
        found_in: &ProjectDatabase,
        file: ruff_db::files::File,
    ) -> anyhow::Result<ruff_db::files::File> {
        let (path, rendering) = match ruff_db::resource::resource_document(found_in, file) {
            Some(document) => (document.path(found_in), true),
            None => (file.path(found_in), false),
        };
        let same = path
            .to_file(self.db)
            .with_context(|| format!("a diagnostic names {path}, which can no longer be read"))?;
        Ok(if rendering {
            ruff_db::resource::resource_module(self.db, same)
        } else {
            same
        })
    }

    /// shows what was held for a format for a program, as one document
    fn finish(mut self) -> anyhow::Result<()> {
        self.show_held()
    }

    fn show_held(&mut self) -> anyhow::Result<()> {
        let held = std::mem::take(&mut self.held);
        if held.is_empty() {
            return Ok(());
        }
        render_diagnostics_as(self.format, self.db, &held)
    }
}

impl Drop for Reports<'_> {
    fn drop(&mut self) {
        // the command is already ending with an error of its own, which is the one it reports
        let _ = self.show_held();
    }
}

fn write_diagnostic_count(out: &mut impl std::io::Write, n: usize) -> anyhow::Result<()> {
    writeln!(out, "Found {n} diagnostic{}", if n == 1 { "" } else { "s" })?;
    Ok(())
}

/// Build a diagnostic for a transpile failure, annotated against the `.by`
/// source. When the failure maps back to a `.by` range, attach it so the
/// diagnostic renders with `--> file:line:col` and a source caret like any
/// other; otherwise fall back to a bare message.
/// a function left to its interpreted definition, as a diagnostic
fn declined_diagnostic(
    file: ruff_db::files::File,
    declined: &by_ir::function::Declined,
) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(
        DiagnosticId::Lint(LintName::of("declined")),
        Severity::Info,
        format!("`{}` was left to its interpreted definition", declined.name),
    );
    if let Some((start, end)) = declined.range {
        diagnostic.annotate(
            Annotation::primary(
                Span::from(file).with_range(TextRange::new(start.into(), end.into())),
            )
            .message(declined.reason.clone()),
        );
    } else {
        diagnostic.sub(SubDiagnostic::new(
            SubDiagnosticSeverity::Info,
            declined.reason.clone(),
        ));
    }
    diagnostic
}

// ── version ──────────────────────────────────────────────────────────────────

/// print basedpython's version as that of `program`, `by` or `ty`
#[allow(clippy::print_stdout)]
pub(crate) fn cmd_version(program: &str, output_format: crate::args::HelpFormat) -> ExitStatus {
    let version = crate::version::version();
    match output_format {
        crate::args::HelpFormat::Text => println!("{program} {version}"),
        crate::args::HelpFormat::Json => {
            println!("{}", serde_json::json!({ "version": version.number() }));
        }
    }
    ExitStatus::Success
}

#[cfg(test)]
mod tests {
    use super::{
        BY_BOOT_PATH, BY_COLLECT_FILENAME, BY_COVERAGE_PLUGIN_FILENAME, BY_DJANGO_FILENAME,
        BY_PROJECT_FILENAME, BY_PYTEST_PLUGIN_FILENAME, BY_REPL_FILENAME, BY_RUNNER_FILENAME,
        BY_TEAMCITY_FILENAME, COMPILABLE_SOURCES, DiscoveredProject, ExistingFiles, NoExtension,
        build_project_db, compile_targets, compiled_module, dotted_module_name,
        in_place_module_name, reverse_dir, reverse_dir_converting,
    };
    // the staging half of what these used to exercise lives in `by_stage` now,
    // because the language server needs the same answers and cannot depend on this
    // crate — and so do the tests for it
    #[cfg(unix)]
    use super::{CheckedAgainst, Interpreter, Probed, RunEnvironment, UserPackages};
    use crate::ExitStatus;
    use by_transforms::config::Config;
    #[cfg(unix)]
    use by_transforms::config::PythonVersion;
    #[cfg(unix)]
    use ruff_db::system::SystemPathBuf;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};

    /// every module of by's own a program run in place imports by name is one `by build` and
    /// `by run` refuse a module of the project of
    #[test]
    fn own_module_names_name_every_module_a_run_imports_by_name() {
        for file in [
            BY_RUNNER_FILENAME,
            by_stage::sourcemap::BY_SOURCEMAP_FILENAME,
            BY_PROJECT_FILENAME,
            BY_REPL_FILENAME,
            BY_PYTEST_PLUGIN_FILENAME,
            BY_DJANGO_FILENAME,
            BY_TEAMCITY_FILENAME,
            BY_COVERAGE_PLUGIN_FILENAME,
            BY_COLLECT_FILENAME,
            BY_BOOT_PATH,
            by_transforms::runtime::FILE_NAME,
        ] {
            let stem = Path::new(file).file_stem().and_then(|stem| stem.to_str());
            assert!(
                stem.is_some_and(|stem| by_stage::staging::OWN_MODULE_NAMES.contains(&stem)),
                "{file}"
            );
        }
    }

    /// a python of a prefix that has several is the one a program is checked against, also where it
    /// is run by a link from outside the prefix. one of another environment is not taken for it, nor
    /// is the place of the user's own packages, which a python built into it has for its own
    #[cfg(unix)]
    #[test]
    fn a_link_to_one_python_of_several_is_checked_against_as_that_one() -> anyhow::Result<()> {
        let directory = tempfile::TempDir::new()?;
        let root = SystemPathBuf::from_path_buf(dunce::canonicalize(directory.path())?)
            .map_err(|path| anyhow::anyhow!("{} is no text", path.display()))?;
        for name in ["python3.12", "python3.13"] {
            for prefix in ["usr", "other"] {
                std::fs::create_dir_all(root.join(format!("{prefix}/lib/{name}/site-packages")))?;
                std::fs::create_dir_all(root.join(format!("{prefix}/bin")))?;
                let python = root.join(format!("{prefix}/bin/{name}"));
                std::fs::write(&python, "")?;
                std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755))?;
            }
        }
        for directory in ["links", "home/bin", "home/lib/python3.12/site-packages"] {
            std::fs::create_dir_all(root.join(directory))?;
        }
        for (link, to) in [
            ("links/inside", "usr/bin/python3.12"),
            ("links/outside", "other/bin/python3.12"),
            ("home/bin/python3.12", "usr/bin/python3.12"),
        ] {
            std::os::unix::fs::symlink(root.join(to), root.join(link))?;
        }

        for (named, prefix, user, checked_against) in [
            ("usr/bin/python3.12", "usr", "home", "usr/bin/python3.12"),
            ("links/inside", "usr", "home", "usr/bin/python3.12"),
            ("links/outside", "usr", "home", "usr"),
            ("home/bin/python3.12", "usr", "home", "usr/bin/python3.12"),
            (
                "other/bin/python3.12",
                "other",
                "other",
                "other/bin/python3.12",
            ),
        ] {
            let path = root.join(named);
            let user_site = root.join(user).join("lib/python3.12/site-packages");
            // a python need not know its executable, nor have the packages of its user on
            for (executable, is_user_site_enabled) in [
                (Some(path.as_std_path().to_path_buf()), true),
                (Some(path.as_std_path().to_path_buf()), false),
                (None, true),
                (None, false),
            ] {
                let environment = RunEnvironment {
                    interpreter: Interpreter {
                        path: path.to_string(),
                        origin: String::new(),
                        is_unknown_to_checker: true,
                        is_from_path: false,
                    },
                    probe: Ok(Probed {
                        version: PythonVersion::PY312,
                        prefix: root.join(prefix),
                        executable,
                        user_site: Some(user_site.clone()),
                        is_user_site_enabled,
                        path: vec![
                            user_site.clone(),
                            root.join(prefix).join("lib/python3.12/site-packages"),
                        ],
                    }),
                };
                assert_eq!(
                    environment.checked_against(),
                    Some(CheckedAgainst {
                        environment: root.join(checked_against),
                        user_packages: is_user_site_enabled.then(|| UserPackages {
                            directory: user_site.clone(),
                            after: Vec::new(),
                        }),
                    }),
                    "{named}"
                );
            }
        }
        Ok(())
    }

    /// the packages of a python's user are searched only where the python says it searches them for
    /// its user, in its order: after those of a virtual environment, and before those of the python
    /// it is of
    #[cfg(unix)]
    #[test]
    fn a_user_s_packages_are_searched_where_python_searches_them() -> anyhow::Result<()> {
        let directory = tempfile::TempDir::new()?;
        let root = SystemPathBuf::from_path_buf(dunce::canonicalize(directory.path())?)
            .map_err(|path| anyhow::anyhow!("{} is no text", path.display()))?;
        let packages = |prefix: &str| root.join(prefix).join("lib/python3.12/site-packages");
        let [venv, user, own, gone] = ["venv", "user", "usr", "gone"].map(packages);
        for packages in [&venv, &user, &own] {
            std::fs::create_dir_all(packages)?;
        }
        std::fs::create_dir_all(root.join("venv/bin"))?;
        std::fs::create_dir_all(root.join("usr/bin"))?;
        std::fs::write(root.join("venv/bin/python3"), "")?;
        std::fs::write(
            root.join("venv/pyvenv.cfg"),
            format!(
                "home = {}\ninclude-system-site-packages = true\nversion = 3.12.1\n",
                root.join("usr/bin")
            ),
        )?;

        let searched_after = |user_site: &str, is_enabled: bool, path: &[&SystemPathBuf]| {
            let environment = RunEnvironment {
                interpreter: Interpreter {
                    path: root.join("venv/bin/python3").to_string(),
                    origin: String::new(),
                    is_unknown_to_checker: true,
                    is_from_path: false,
                },
                probe: Ok(Probed {
                    version: PythonVersion::PY312,
                    prefix: root.join("venv"),
                    executable: None,
                    user_site: Some(SystemPathBuf::from(user_site)),
                    is_user_site_enabled: is_enabled,
                    path: path.iter().copied().cloned().collect(),
                }),
            };
            let user_packages = environment.checked_against()?.user_packages?;
            Some((user_packages.directory, user_packages.after))
        };
        assert_eq!(
            searched_after(user.as_str(), true, &[&venv, &user, &own]),
            Some((user.clone(), vec![venv.clone()]))
        );
        assert_eq!(
            searched_after(user.as_str(), true, &[&user, &venv, &own]),
            Some((user.clone(), Vec::new()))
        );
        assert_eq!(searched_after(user.as_str(), true, &[&venv, &own]), None);
        assert_eq!(
            searched_after(gone.as_str(), true, &[&venv, &gone, &own]),
            None
        );
        // on `sys.path` for another reason, such as a `PYTHONPATH` that names it
        assert_eq!(searched_after(user.as_str(), false, &[&user, &venv]), None);
        // `USER_SITE` can be set to anything
        assert_eq!(searched_after("42", true, &[&venv, &user, &own]), None);
        Ok(())
    }

    /// a compiled module carries its name into every type it emits, and cpython
    /// reads a class's `__module__` off the front of that — so the name of a file
    /// inside the tree is the whole path to it, not the file's own stem
    #[test]
    fn a_file_inside_the_tree_is_named_for_its_whole_path() {
        assert_eq!(
            dotted_module_name(Path::new("pkg/sub/main.py")),
            Ok(by_ir::ModuleName::new("pkg.sub.main"))
        );
        assert_eq!(
            dotted_module_name(Path::new("top.py")),
            Ok(by_ir::ModuleName::new("top"))
        );
    }

    /// a package's `__init__` is not a module beside the package, it *is* the
    /// package — which is the module a class written in it belongs to
    #[test]
    fn a_packages_init_is_named_for_the_package() {
        let name = dotted_module_name(Path::new("pkg/__init__.py"));
        assert_eq!(name, Ok(by_ir::ModuleName::package("pkg")));
        // and its artefact is the `__init__` inside the package, not a file
        // called `pkg` beside it — that is the only place cpython's finder looks
        assert_eq!(
            name.map(|name| name.relative_path(".so")),
            Ok(PathBuf::from("pkg/__init__.so"))
        );
        // and at the root there is no package for it to be, so there is no name
        assert_eq!(
            dotted_module_name(Path::new("__init__.py")),
            Err(NoExtension::RootInitializer)
        );
    }

    /// an extension is laid out where the python of its source is, whatever names that source:
    /// the resolver, which knows nothing `import` cannot spell, or the path itself
    #[test]
    fn a_compiled_module_is_laid_out_beside_its_python() {
        for (resolved, root, python, name, directory) in [
            (Some("pkg.m"), "", "pkg/m.py", "pkg.m", ""),
            (Some("pkg.m"), "src", "src/pkg/m.py", "pkg.m", "src"),
            // the root nearest the file is not always the one the resolver finds it below
            (Some("src.pkg.m"), "src", "src/pkg/m.py", "src.pkg.m", ""),
            // `pkg/foo/__init__.py` is found ahead of it
            (None, "", "pkg/foo.py", "pkg.foo", ""),
            (None, "", "app/0001_initial.py", "app.0001_initial", ""),
            (None, "src", "src/app/class.py", "app.class", "src"),
            (None, "", "2-run.py", "2-run", ""),
        ] {
            assert_eq!(
                compiled_module(resolved, Path::new(root), Path::new(python)),
                Ok((by_ir::ModuleName::new(name), PathBuf::from(directory))),
                "{python}"
            );
        }
        assert_eq!(
            compiled_module(
                Some("pkg"),
                Path::new("src"),
                Path::new("src/pkg/__init__.py")
            ),
            Ok((by_ir::ModuleName::package("pkg"), PathBuf::from("src")))
        );
        let below = |directory: &str| NoExtension::DirectoryNoImportNames(directory.to_owned());
        for (python, reason) in [
            ("__init__.py", NoExtension::RootInitializer),
            ("app/a.b.py", NoExtension::DotInName("a.b".to_owned())),
            ("my-app/x.py", below("my-app")),
            ("my-app/__init__.py", below("my-app")),
            ("app/v1.2/sub/x.py", below("v1.2")),
            ("app/a b.py", NoExtension::NoInitSymbol("a b".to_owned())),
        ] {
            assert_eq!(
                compiled_module(None, Path::new(""), Path::new(python)),
                Err(reason),
                "{python}"
            );
        }
    }

    /// a program run in place imports a `.by` by its path below the nearest directory at the head
    /// of `sys.path`: the root of a module tree is no package of another's
    #[test]
    fn a_module_run_in_place_is_named_below_the_nearest_directory_of_the_search_path() {
        let root = std::env::temp_dir().join("by-in-place-names");
        let search_path = [root.clone(), root.join("src")];
        let name = |path: &str| in_place_module_name(&search_path, &root.join(path));
        assert_eq!(name("src/pkg/m.by"), Some(by_ir::ModuleName::new("pkg.m")));
        assert_eq!(
            name("src/pkg/__init__.by"),
            Some(by_ir::ModuleName::package("pkg"))
        );
        assert_eq!(name("tool.by"), Some(by_ir::ModuleName::new("tool")));
        assert_eq!(
            in_place_module_name(&search_path[1..], &root.join("tool.by")),
            None,
            "a module no directory of the search path holds has no name"
        );
        assert_eq!(
            name("pkg/0001_a.by"),
            Some(by_ir::ModuleName::new("pkg.0001_a"))
        );
        for python_only in ["my-dir/pkg/m.by", "pkg/a b.by", "pkg/a.b.by"] {
            assert_eq!(name(python_only), None, "{python_only}");
        }
    }

    /// `by compile` claims a `.byi` with the sources of the tree it writes, and compiles none:
    /// neither the stub beside the `.by` it describes nor one with no implementation
    #[test]
    fn compile_targets_leave_out_every_stub() -> anyhow::Result<()> {
        let dir = tempfile::TempDir::new()?;
        for (name, source) in [
            ("module.by", "def tag() -> int:\n    return 1\n"),
            ("module.byi", "def tag() -> int: ...\n"),
            ("alone.byi", "def tag() -> int: ...\n"),
            ("script.py", "x = 1\n"),
        ] {
            std::fs::write(dir.path().join(name), source)?;
        }
        let project = DiscoveredProject::discover(dir.path())?;
        let (db, claimed, _, _) = build_project_db(&project, COMPILABLE_SOURCES, None)?;
        let named = |sources: Vec<&(PathBuf, ruff_db::files::File)>| -> Vec<String> {
            sources
                .iter()
                .filter_map(|(path, _)| Some(path.file_name()?.to_str()?.to_owned()))
                .collect()
        };
        assert_eq!(
            named(claimed.iter().collect()),
            ["alone.byi", "module.by", "module.byi", "script.py"]
        );
        assert_eq!(
            named(compile_targets(&db, &claimed).collect()),
            ["module.by", "script.py"]
        );
        Ok(())
    }

    /// a source that declares its own encoding converts like any other, and the
    /// declaration is rewritten to name what the converted file actually holds
    #[test]
    fn a_source_that_declares_its_encoding_converts() -> anyhow::Result<()> {
        let dir = tempfile::TempDir::new()?;
        // PEP 263: a declared latin-1 encoding, and a byte no utf-8 decoder accepts
        let latin1 = dir.path().join("latin_1.py");
        std::fs::write(&latin1, b"# -*- coding: latin-1 -*-\ns = '\xdf'\n")?;

        let status = reverse_dir(dir.path(), ExistingFiles::Keep, &Config::default())?;

        assert!(matches!(status, ExitStatus::Success));
        assert!(!latin1.exists());
        let converted = std::fs::read_to_string(dir.path().join("latin_1.by"))?;
        assert!(
            converted.contains("coding: utf-8"),
            "the declaration still names an encoding the file no longer has: {converted}"
        );
        assert!(
            converted.contains('\u{df}'),
            "the text did not survive decoding: {converted}"
        );
        Ok(())
    }

    /// a source this build cannot decode must not take the project down with it:
    /// everything else still converts, the undecodable file is left exactly as it
    /// was found, and the exit status still says something did not convert
    #[test]
    fn a_source_that_cannot_be_decoded_is_skipped_not_fatal() -> anyhow::Result<()> {
        let dir = tempfile::TempDir::new()?;
        let good = dir.path().join("good.py");
        std::fs::write(&good, "x = 1\n")?;
        // an encoding with no built-in decoder, and bytes no utf-8 decoder accepts
        let jis = dir.path().join("jis.py");
        std::fs::write(&jis, b"# coding: shift_jis\ns = '\x82\xa0'\n")?;

        let status = reverse_dir(dir.path(), ExistingFiles::Keep, &Config::default())?;

        assert!(matches!(status, ExitStatus::Failure));
        assert!(dir.path().join("good.by").is_file());
        assert!(!good.exists());
        // untouched: neither converted nor deleted
        assert!(jis.is_file());
        assert!(!dir.path().join("jis.by").exists());
        Ok(())
    }

    /// a source whose conversion the transpiler gives up on is skipped the same
    /// way an unreadable one is, rather than costing every other file in the tree
    /// its conversion
    #[test]
    fn a_source_the_transpiler_rejects_is_skipped_not_fatal() -> anyhow::Result<()> {
        let dir = tempfile::TempDir::new()?;
        std::fs::write(dir.path().join("good.py"), "x = 1\n")?;
        let bad = dir.path().join("bad.py");
        std::fs::write(&bad, "y = 2\n")?;

        let status = reverse_dir_converting(
            dir.path(),
            ExistingFiles::Keep,
            &Config::default(),
            |source, _| {
                if source.starts_with('y') {
                    Err("nope".to_string())
                } else {
                    Ok(source.to_string())
                }
            },
        )?;

        assert!(matches!(status, ExitStatus::Failure));
        assert!(dir.path().join("good.by").is_file());
        assert!(bad.is_file());
        assert!(!dir.path().join("bad.by").exists());
        Ok(())
    }

    /// the checker underneath the transpiler can panic on one file — a salsa cycle
    /// that will not converge, say. that must cost the caller that file, not the
    /// whole tree, exactly as `by check` reports a panic against the file it was
    /// checking and carries on
    #[test]
    fn a_source_that_panics_the_checker_is_skipped_not_fatal() -> anyhow::Result<()> {
        let dir = tempfile::TempDir::new()?;
        std::fs::write(dir.path().join("good.py"), "x = 1\n")?;
        let exploding = dir.path().join("exploding.py");
        std::fs::write(&exploding, "y = 2\n")?;

        let status = reverse_dir_converting(
            dir.path(),
            ExistingFiles::Keep,
            &Config::default(),
            |source, _| {
                assert!(!source.starts_with('y'), "boom");
                Ok(source.to_string())
            },
        )?;

        assert!(matches!(status, ExitStatus::Failure));
        assert!(dir.path().join("good.by").is_file());
        // left exactly as it was found: neither converted nor deleted
        assert!(exploding.is_file());
        assert!(!dir.path().join("exploding.by").exists());
        Ok(())
    }

    /// a `.by` that is already there is one the author wrote, so neither it nor the `.py` that
    /// would be converted over it is lost
    #[test]
    fn reversing_keeps_a_different_file_where_it_would_write() -> anyhow::Result<()> {
        let dir = tempfile::TempDir::new()?;
        for (name, text) in [
            ("a.py", "x = 1\n"),
            ("a.by", "# mine\n"),
            ("b.pyi", "y: int\n"),
            ("b.byi", "# mine\n"),
            ("c.py", "z = 3\n"),
            // what `d.py` converts to already
            ("d.py", "w = 4\n"),
            ("d.by", "w = 4\n"),
        ] {
            std::fs::write(dir.path().join(name), text)?;
        }
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).ok();

        let status = reverse_dir(dir.path(), ExistingFiles::Keep, &Config::default())?;

        assert!(matches!(status, ExitStatus::Failure));
        assert_eq!(read("a.py").as_deref(), Some("x = 1\n"));
        assert_eq!(read("a.by").as_deref(), Some("# mine\n"));
        assert_eq!(read("b.pyi").as_deref(), Some("y: int\n"));
        assert_eq!(read("b.byi").as_deref(), Some("# mine\n"));
        assert_eq!((read("c.py"), read("c.by").is_some()), (None, true));
        assert_eq!((read("d.py"), read("d.by").is_some()), (None, true));

        let status = reverse_dir(dir.path(), ExistingFiles::Overwrite, &Config::default())?;

        assert!(matches!(status, ExitStatus::Success));
        assert_eq!(
            (read("a.py"), read("a.by").as_deref()),
            (None, Some("x = 1\n"))
        );
        Ok(())
    }

    /// what a link at the destination leads to can be the very source that is removed once it is
    /// converted, so the link is replaced and never written through
    #[cfg(unix)]
    #[test]
    fn reversing_never_writes_through_a_link() -> anyhow::Result<()> {
        use std::os::unix::fs::symlink;

        let dir = tempfile::TempDir::new()?;
        std::fs::write(dir.path().join("a.py"), "x = 1\n")?;
        std::fs::write(dir.path().join("b.py"), "y = 2\n")?;
        symlink("a.py", dir.path().join("a.by"))?;
        symlink("a.py", dir.path().join("b.by"))?;
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).ok();

        let status = reverse_dir(dir.path(), ExistingFiles::Keep, &Config::default())?;

        assert!(matches!(status, ExitStatus::Failure));
        assert_eq!(read("a.py").as_deref(), Some("x = 1\n"));
        assert_eq!(read("b.py").as_deref(), Some("y = 2\n"));

        let status = reverse_dir(dir.path(), ExistingFiles::Overwrite, &Config::default())?;

        assert!(matches!(status, ExitStatus::Success));
        assert_eq!(read("a.by").as_deref(), Some("x = 1\n"));
        assert_eq!(read("b.by").as_deref(), Some("y = 2\n"));
        Ok(())
    }

    /// one destination that cannot be written costs no other file its conversion
    #[test]
    fn reversing_goes_on_past_a_file_it_cannot_write() -> anyhow::Result<()> {
        let dir = tempfile::TempDir::new()?;
        for name in ["a.py", "b.py", "c.py", "d.py"] {
            std::fs::write(dir.path().join(name), "x = 1\n")?;
        }
        std::fs::create_dir(dir.path().join("b.by"))?;
        let read_only = dir.path().join("c.by");
        std::fs::write(&read_only, "# mine\n")?;
        let mut permissions = std::fs::metadata(&read_only)?.permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&read_only, permissions)?;

        let status = reverse_dir(dir.path(), ExistingFiles::Overwrite, &Config::default())?;

        assert!(matches!(status, ExitStatus::Failure));
        assert!(dir.path().join("a.by").is_file());
        assert!(dir.path().join("b.py").is_file());
        assert!(dir.path().join("c.py").is_file());
        assert_eq!(std::fs::read_to_string(&read_only)?, "# mine\n");
        assert!(dir.path().join("d.by").is_file());
        Ok(())
    }

    /// a python directory without an `__init__.py` is a namespace package, and a basedpython
    /// one holding a module is not, so the conversion declares the namespace packages it finds
    #[test]
    fn reversing_declares_the_namespace_packages_it_would_change() -> anyhow::Result<()> {
        let dir = tempfile::TempDir::new()?;
        let pyproject = dir.path().join("pyproject.toml");
        std::fs::write(&pyproject, "[project]\nname = \"p\"\nversion = \"0.1.0\"\n")?;
        let core = dir.path().join("src/plugins/core");
        std::fs::create_dir_all(&core)?;
        std::fs::write(core.join("c.py"), "z = 3\n")?;
        let package = dir.path().join("src/pkg");
        std::fs::create_dir_all(&package)?;
        std::fs::write(package.join("__init__.py"), "x = 1\n")?;
        std::fs::write(package.join("a.py"), "y = 2\n")?;

        let status = reverse_dir(dir.path(), ExistingFiles::Keep, &Config::default())?;

        assert!(matches!(status, ExitStatus::Success));
        let configuration: toml::Table = std::fs::read_to_string(&pyproject)?.parse()?;
        assert_eq!(
            configuration["tool"]["basedpython"]["environment"]["namespace-packages"],
            toml::Value::Array(vec!["src/plugins".into(), "src/plugins/core".into()]),
            "a package with an initializer is a regular package already"
        );
        Ok(())
    }

    /// a directory holding a basedpython module is a package without its `__init__.by`, so an
    /// empty `__init__.py` converts to nothing. one that says something, or that is all the
    /// directory holds, stays
    #[test]
    fn reversing_leaves_out_an_initializer_a_package_does_not_need() -> anyhow::Result<()> {
        let dir = tempfile::TempDir::new()?;
        std::fs::write(
            dir.path().join("pyproject.toml"),
            "[project]\nname = \"p\"\nversion = \"0.1.0\"\n",
        )?;
        for (path, text) in [
            ("src/empty/__init__.py", ""),
            ("src/empty/a.py", "x = 1\n"),
            ("src/documented/__init__.py", "\"\"\"a package\"\"\"\n"),
            ("src/documented/a.py", "x = 1\n"),
            ("src/alone/__init__.py", ""),
        ] {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().expect("a file has a parent"))?;
            std::fs::write(path, text)?;
        }

        let status = reverse_dir(dir.path(), ExistingFiles::Keep, &Config::default())?;

        assert!(matches!(status, ExitStatus::Success));
        assert!(!dir.path().join("src/empty/__init__.by").exists());
        assert!(!dir.path().join("src/empty/__init__.py").exists());
        assert!(dir.path().join("src/documented/__init__.by").is_file());
        assert!(dir.path().join("src/alone/__init__.by").is_file());
        Ok(())
    }

    /// a project configured by `[tool.ty]` alone keeps being: a `[tool.basedpython]` table beside
    /// it would have it ignored
    #[test]
    fn reversing_declares_packages_in_the_table_that_is_read() -> anyhow::Result<()> {
        let dir = tempfile::TempDir::new()?;
        let pyproject = dir.path().join("pyproject.toml");
        std::fs::write(
            &pyproject,
            "[project]\nname = \"p\"\nversion = \"0.1.0\"\n\n\
             [tool.ty.rules]\ndivision-by-zero = \"warn\"\n",
        )?;
        std::fs::create_dir_all(dir.path().join("src/plugins"))?;
        std::fs::write(dir.path().join("src/plugins/m.py"), "x = 1\n")?;

        let status = reverse_dir(dir.path(), ExistingFiles::Keep, &Config::default())?;

        assert!(matches!(status, ExitStatus::Success));
        let configuration: toml::Table = std::fs::read_to_string(&pyproject)?.parse()?;
        assert_eq!(
            configuration["tool"]["ty"]["environment"]["namespace-packages"],
            toml::Value::Array(vec!["src/plugins".into()]),
        );
        assert!(configuration["tool"].get("basedpython").is_none());
        Ok(())
    }

    /// a directory python cannot import by name holds no package to declare, nor does one outside
    /// a package root, a namespace package already declared is not declared twice, and a table
    /// written inline is written into
    #[test]
    fn reversing_declares_only_what_is_missing() -> anyhow::Result<()> {
        let dir = tempfile::TempDir::new()?;
        let pyproject = dir.path().join("pyproject.toml");
        std::fs::write(
            &pyproject,
            "[project]\nname = \"p\"\nversion = \"0.1.0\"\n\n\
             [tool.basedpython]\n\
             environment = { python-version = \"3.13\", namespace-packages = [\"src/plugins\"] }\n",
        )?;
        for path in [
            "src/my-scripts/helpers/h.py",
            "src/plugins/a/m.py",
            "src/other/n.py",
            "tools/t.py",
        ] {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().expect("a file has a parent"))?;
            std::fs::write(path, "x = 1\n")?;
        }

        let status = reverse_dir(dir.path(), ExistingFiles::Keep, &Config::default())?;

        assert!(matches!(status, ExitStatus::Success));
        let configuration: toml::Table = std::fs::read_to_string(&pyproject)?.parse()?;
        assert_eq!(
            configuration["tool"]["basedpython"]["environment"]["namespace-packages"],
            toml::Value::Array(vec![
                "src/plugins".into(),
                "src/other".into(),
                "src/plugins/a".into()
            ]),
        );
        assert_eq!(
            configuration["tool"]["basedpython"]["environment"]["python-version"],
            toml::Value::from("3.13"),
        );
        Ok(())
    }

    /// a stub-only `__init__.pyi` makes a package of the directory to a type checker alone:
    /// python runs no initializer of it, so it stays a namespace package, and keeps its stub
    #[test]
    fn reversing_keeps_a_stub_only_package_a_namespace_package() -> anyhow::Result<()> {
        let dir = tempfile::TempDir::new()?;
        let pyproject = dir.path().join("pyproject.toml");
        std::fs::write(&pyproject, "[project]\nname = \"p\"\nversion = \"0.1.0\"\n")?;
        let package = dir.path().join("src/pkg");
        std::fs::create_dir_all(&package)?;
        std::fs::write(package.join("__init__.pyi"), "")?;
        std::fs::write(package.join("a.py"), "x = 1\n")?;

        let status = reverse_dir(dir.path(), ExistingFiles::Keep, &Config::default())?;

        assert!(matches!(status, ExitStatus::Success));
        assert!(package.join("__init__.byi").is_file());
        let configuration: toml::Table = std::fs::read_to_string(&pyproject)?.parse()?;
        assert_eq!(
            configuration["tool"]["basedpython"]["environment"]["namespace-packages"],
            toml::Value::Array(vec!["src/pkg".into()]),
        );
        Ok(())
    }
}
