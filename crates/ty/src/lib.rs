mod args;
mod by_collect;
mod by_commands;
mod by_coverage;
mod by_init;
mod by_lowering;
mod by_merge_driver;
mod by_project_server;
mod by_repl;
mod by_reverse_packages;
mod by_signals;
mod by_source_encoding;
mod by_wheels;
mod command_line;
mod logging;
mod printer;
mod python_version;
mod rule;
mod server;
mod version;

use std::fmt::Display;
use std::io::{self, BufWriter, Write};
use std::process::{ExitCode, Termination};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use anyhow::{Context, anyhow};
use clap::{CommandFactory, Parser};
use colored::Colorize;
use crossbeam::channel as crossbeam_channel;
use rayon::ThreadPoolBuilder;
use ruff_command_line::TerminalColor;
use ruff_db::cancellation::{Canceled, CancellationToken, CancellationTokenSource};
use ruff_db::diagnostic::{
    Diagnostic, DiagnosticId, DisplayDiagnosticConfig, Severity, UnifiedFile,
};
use ruff_db::files::File;
use ruff_db::system::{OsSystem, System, SystemPath, SystemPathBuf};
use ruff_db::{STACK_SIZE, max_parallelism};
use ruff_diagnostics::Applicability;
use ruff_python_ast::script::ScriptTag;
use ruff_ranged_value::RangedValue;
use salsa::Database;
use ty_combine::Combine;
use ty_project::api_lock::{api_lock_target, read_api_lock};
use ty_project::baseline::retain_visible_diagnostics;
use ty_project::metadata::Options;
use ty_project::metadata::options::EnvironmentOptions;
use ty_project::metadata::python_version::SupportedPythonVersion;
use ty_project::metadata::settings::TerminalSettings;
use ty_project::metadata::value::RelativePathBuf;
use ty_project::watch::ProjectWatcher;
use ty_project::{
    ChangeResult, CollectReporter, Db, Project, ScriptEnvironmentAvailability, UseUv,
    UvSyncProgress, watch,
};
use ty_project::{ProjectDatabase, ProjectMetadata, ProjectReloadResult};
use ty_python_semantic::api_lockfile::{ApiLockTarget, FORMAT_VERSION, format_version};
use ty_python_semantic::{fix_all_diagnostics, suppress_all_diagnostics};
use ty_static::EnvVars;

use crate::args::{CheckCommand, Command, ExplainCommand};
use crate::logging::{IndicatifWriter, VerbosityLevel, setup_tracing};
use crate::printer::Printer;
pub use args::Cli;

pub fn run() -> anyhow::Result<ExitStatus> {
    run_from_args(wild::args_os())
}

/// run ty with an explicit arg list — used by `by` to pass remapped args without a subprocess
fn run_from_args<I, T>(iter: I) -> anyhow::Result<ExitStatus>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    // before anything else can run long enough for a rebuild to replace the executable, so that
    // a build tree this process writes or reloads into names the binary it is actually running
    by_stage::record::pin_executable();
    setup_rayon();
    ruff_db::set_program_version(crate::version::version().to_string()).unwrap();

    let args = iter.into_iter().map(Into::into);
    let args =
        ruff_command_line::expand_args(args).context("Failed to read CLI arguments from file")?;
    let args = Cli::parse_from(args);

    // type inference recurses with the shape of the program it is checking, so
    // how deep a file it can survive is decided by the stack it runs on. the
    // rayon pool asks for `STACK_SIZE`, but the thread a process starts on gets a
    // platform default — 1 MiB on windows — and a command that infers on the
    // calling thread rather than through the pool (a single-file `transpile`,
    // `compile`'s check and lowering) overflowed it there. so the whole command
    // runs on a thread this codebase has sized for the job, wherever it is
    // dispatched to. a command does more per term than a check does, since it
    // lowers the expression as well as inferring it, and `STACK_SIZE` is sized to
    // leave room for that
    std::thread::scope(|scope| {
        let command = std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn_scoped(scope, || run_command(args.command))
            .context("failed to start the worker thread")?;
        match command.join() {
            Ok(status) => status,
            // the panic has already been reported by the default hook; carrying
            // it across the join keeps the process behaving as if it never moved
            // off the starting thread
            Err(payload) => std::panic::resume_unwind(payload),
        }
    })
}

fn run_command(command: Command) -> anyhow::Result<ExitStatus> {
    match command {
        Command::Check(check_args) => run_check(check_args),
        Command::Server(server_args) => server::run(&server_args),
        Command::Version { output_format } => Ok(by_commands::cmd_version_by(output_format)),
        Command::GenerateShellCompletion { shell } => {
            // The generator panics on write errors. Handle stdout errors in the CLI instead.
            let mut completions = Vec::new();
            shell.generate(&mut Cli::command(), &mut completions);
            io::stdout().lock().write_all(&completions)?;
            Ok(ExitStatus::Success)
        }
        Command::Explain { command } => match command {
            ExplainCommand::Rule {
                rule,
                output_format,
            } => {
                if let Some(name) = rule {
                    rule::rule(&name, output_format)?;
                } else {
                    rule::rules(output_format)?;
                }
                Ok(ExitStatus::Success)
            }
        },
        Command::Run {
            module,
            args,
            min_version,
            python,
            launcher,
            lowering,
            compiled,
            in_build,
            // a program always runs in place: the flag is taken for the clients that pass it
            in_place: _,
            coverage,
            profile,
            notes,
        } => by_commands::cmd_run(
            module.as_deref(),
            &args,
            min_version.as_deref(),
            &lowering,
            by_commands::RunFlags {
                compiled,
                in_build,
                python: python.as_deref(),
                launcher: launcher.as_deref(),
                coverage: coverage.as_deref(),
                profile: profile.as_deref(),
                notes: notes.as_deref(),
            },
        ),
        Command::Repl {
            min_version,
            python,
            lowering,
            session_file,
            events,
            module,
            // a session always runs in place: the flag is taken for the clients that pass it
            in_place: _,
        } => by_repl::cmd_repl(
            min_version.as_deref(),
            &lowering,
            &by_repl::ReplFlags {
                python: python.as_deref(),
                session_file: session_file.as_deref(),
                events,
                module: module.as_deref(),
            },
        ),
        Command::Init {
            path,
            name,
            lib,
            app: _,
            python_version,
            git_merge,
            no_git_merge,
            no_sync,
        } => {
            let kind = if lib {
                by_init::ProjectKind::Library
            } else {
                by_init::ProjectKind::Application
            };
            let version = python_version
                .unwrap_or_else(|| by_commands::default_project_python_version().to_string());
            let git_merge = match (git_merge, no_git_merge) {
                (true, _) => by_init::GitMerge::Enable,
                (_, true) => by_init::GitMerge::Skip,
                _ => by_init::GitMerge::Ask,
            };
            let sync = if no_sync {
                by_init::Sync::Skip
            } else {
                by_init::Sync::Create
            };
            by_init::cmd_init(
                path.as_deref(),
                name.as_deref(),
                kind,
                &version,
                git_merge,
                sync,
            )
        }
        Command::Restage {
            build_directory,
            files,
        } => by_commands::cmd_restage(&build_directory, &files),
        Command::Retranspile { run, files } => by_commands::cmd_retranspile(&run, &files),
        Command::Flags => by_commands::cmd_command_line_flags(),
        Command::CollectTests {
            out,
            python,
            until_stdin_closes,
            files,
        } => by_collect::cmd_collect_tests(&out, python.as_deref(), &files, until_stdin_closes),
        Command::Build {
            min_version,
            wheels,
            out,
            print_manifest,
            layout,
            output_format,
            lowering,
        } => {
            if wheels {
                by_wheels::cmd_build_wheels(out.as_deref(), &lowering)
            } else {
                by_commands::cmd_build(
                    min_version.as_deref(),
                    &lowering,
                    out.as_deref(),
                    print_manifest,
                    layout.map(|layout| match layout {
                        args::BuildLayout::Wheel => by_stage::staging::TreeLayout::Wheel,
                        args::BuildLayout::Mirror => by_stage::staging::TreeLayout::Mirror,
                    }),
                    output_format.map(Into::into).unwrap_or_default(),
                )
            }
        }
        Command::Compile {
            files,
            output,
            verbose,
            emit_c_only,
            no_any,
            require_native,
            no_verify_install,
            annotate,
            licence_recheck,
            lowering,
        } => by_commands::cmd_compile(
            &files,
            output.as_deref(),
            by_commands::CompileFlags {
                verbose,
                emit_c_only,
                annotate,
                lowering,
                options: by_build::Options {
                    no_any,
                    require_native,
                    annotate,
                    recheck_licences: licence_recheck,
                    fallback: None,
                    language: by_irbuild::Language::default(),
                    verify_install: !no_verify_install,
                    follow_recursion_limit: true,
                    bind_functions_early: false,
                },
            },
        ),
        Command::Transpile {
            file,
            reverse,
            min_version,
            lowering,
        } => by_commands::cmd_transpile(file.as_ref(), reverse, min_version.as_deref(), &lowering),
        Command::MergeDriver {
            base,
            ours,
            theirs,
            marker_size,
            path,
            base_label,
            ours_label,
            theirs_label,
        } => by_merge_driver::cmd_merge_driver(&by_merge_driver::DriverArgs {
            base,
            ours,
            theirs,
            marker_size,
            path,
            base_label,
            ours_label,
            theirs_label,
        }),
        Command::GenerateApiFile {
            output,
            stdout,
            project,
            python,
            python_version,
        } => run_generate_api_file(output, stdout, project, python, python_version),
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "args are owned in clap; passing by value keeps the call site flat"
)]
fn run_generate_api_file(
    output: Option<std::path::PathBuf>,
    stdout: bool,
    project: Option<SystemPathBuf>,
    python: Option<SystemPathBuf>,
    python_version: Option<crate::python_version::PythonVersion>,
) -> anyhow::Result<ExitStatus> {
    let cwd = {
        let cwd = std::env::current_dir().context("Failed to get the current working directory")?;
        SystemPathBuf::from_path_buf(cwd).map_err(|path| {
            anyhow!(
                "The current working directory `{}` contains non-Unicode characters. ty only supports Unicode paths.",
                path.display()
            )
        })?
    };

    let project_path = project
        .as_ref()
        .map(|p| {
            if p.as_std_path().is_dir() {
                Ok(SystemPath::absolute(p, &cwd))
            } else {
                Err(anyhow!("Provided project path `{p}` is not a directory"))
            }
        })
        .transpose()?
        .unwrap_or_else(|| cwd.clone());

    let system = OsSystem::new(&cwd);

    // the project is the directory the command runs in, or `--project`, and never the uv
    // workspace that holds it, whatever `TY_UV` says: a lockfile describes one package's api,
    // and read as a workspace's root, a member's would describe every member's modules
    let mut project_metadata = ProjectMetadata::discover(&project_path, &system)?;
    project_metadata.apply_configuration_files(&system)?;

    let cli_options = ty_project::metadata::options::Options {
        environment: Some(EnvironmentOptions {
            python_version: python_version.map(Into::into).map(RangedValue::cli),
            python: python.map(RelativePathBuf::cli),
            ..EnvironmentOptions::default()
        }),
        ..ty_project::metadata::options::Options::default()
    };
    project_metadata.set_override_options(cli_options);

    // with the checkers `by check` registers, so a name records the type the check reads: a
    // django setting's is the settings module's, and `Any` without them
    let db = by_stage::project::project_database(project_metadata, system)?;
    // the lockfile the command regenerates, which `--stdout` prints rather than writes
    let output_path = match output {
        Some(output) => SystemPath::absolute(
            SystemPathBuf::from_path_buf(output).map_err(|path| {
                anyhow!(
                    "The output path `{}` contains non-Unicode characters",
                    path.display()
                )
            })?,
            &cwd,
        ),
        None => db.project().api_lock_path(&db),
    };
    let existing = read_api_lock(ruff_db::Db::system(&db), &output_path);
    let (target, existing) = match python_version {
        // the project's settings are already at `--python-version`, which the header names
        Some(version) => (
            ApiLockTarget::Version(ruff_python_ast::PythonVersion::from(
                SupportedPythonVersion::from(version),
            )),
            existing.ok().flatten(),
        ),
        None => {
            let existing = existing.with_context(|| {
                format!(
                    "Failed to read `{output_path}`, whose `#python:` header names the \
                    python to generate it for; pass `--python-version` to name one"
                )
            })?;
            let target = api_lock_target(existing.as_deref()).with_context(|| {
                format!("`{output_path}` names a python version by cannot read")
            })?;
            (target, existing)
        }
    };
    let lockfile = db
        .project()
        .api_lock(&db, target)
        .render(by_version::VERSION);
    // a lockfile in another format differs from the first line whatever the api says, so the
    // diff a reviewer reads is explained here
    if let Some(format) = existing.as_deref().and_then(format_version)
        && format != FORMAT_VERSION
    {
        writeln!(
            std::io::stderr().lock(),
            "`{output_path}` is written in format `v={format}`, and this by writes \
            `v={FORMAT_VERSION}`, which records the api differently"
        )?;
    }

    if stdout {
        let mut out = std::io::stdout().lock();
        out.write_all(lockfile.as_bytes())?;
    } else {
        std::fs::write(output_path.as_std_path(), lockfile)
            .with_context(|| format!("Failed to write {output_path}"))?;
    }

    std::mem::forget(db);
    Ok(ExitStatus::Success)
}

fn run_check(args: CheckCommand) -> anyhow::Result<ExitStatus> {
    // Enabled ANSI colors on Windows 10.
    #[cfg(windows)]
    assert!(colored::control::set_virtual_terminal(true).is_ok());

    let color = TerminalColor::resolve(args.color);
    colored::control::set_override(color.should_colorize(&io::stdout()));

    if let Some(color_override) = color.as_override() {
        // indicatif bars styled while hidden use the stdout setting (`set_colors_enabled`)
        // even when later drawn on stderr. Bars styled after attachment to stderr use its setting.
        console::set_colors_enabled(color_override);
        console::set_colors_enabled_stderr(color_override);
    }

    let verbosity = args.verbosity.level();
    let printer = Printer::new(verbosity, args.no_progress);
    let progress = indicatif::MultiProgress::with_draw_target(printer.progress_target());
    let tracing_progress = progress.clone();
    let _guard = setup_tracing(verbosity, color, move || {
        IndicatifWriter::stderr(tracing_progress.clone())
    })?;

    tracing::debug!("Version: {}", version::version());

    // The base path to which all CLI arguments are relative to.
    let cwd = current_directory()?;

    let project_path = args
        .project
        .as_ref()
        .map(|project| {
            if project.as_std_path().is_dir() {
                Ok(SystemPath::absolute(project, &cwd))
            } else {
                Err(anyhow!(
                    "Provided project path `{project}` is not a directory"
                ))
            }
        })
        .transpose()?
        .unwrap_or_else(|| cwd.clone());

    let check_paths: Vec<_> = args
        .paths
        .iter()
        .map(|path| SystemPath::absolute(path, &cwd))
        .collect();

    let check_paths_given = !check_paths.is_empty();

    let mode = if args.fix {
        MainLoopMode::Fix(FixMode::ApplyFixes)
    } else if args.add_ignore {
        MainLoopMode::Fix(FixMode::AddIgnore)
    } else if args.update_baseline {
        MainLoopMode::UpdateBaseline
    } else {
        MainLoopMode::Check
    };

    let system = OsSystem::new(&cwd);
    let watch = args.watch;
    let exit_zero = args.exit_zero;
    let memory_report = std::env::var(EnvVars::TY_MEMORY_REPORT).ok();
    let config_file = args
        .config_file
        .as_ref()
        .map(|path| SystemPath::absolute(path, &cwd));
    let force_exclude = args.force_exclude();

    let use_uv = UseUv::from_system(&system);
    let mut project_metadata = match &config_file {
        Some(config_file) => {
            ProjectMetadata::from_config_file(config_file.clone(), &project_path, &system)?
        }
        None => ProjectMetadata::discover(&project_path, &system)?,
    }
    .with_uv_workspace_discovery(use_uv.is_some_and(UseUv::workspace_discovery_enabled));

    let no_server = args.no_server;
    let env_options = Options::from_uv_mode(use_uv.map(RangedValue::cli));
    project_metadata.set_override_options(env_options.combine(args.into_options()));
    if project_metadata.uv_workspace_discovery_enabled()
        && let [path] = check_paths.as_slice()
        && system.is_file(path)
        && system
            .read_to_string(path)
            .is_ok_and(|source| ScriptTag::parse(&source).is_some())
    {
        // A single PEP 723 script uses its own uv environment, even with an explicit ty
        // configuration file. The other explicit paths still discover workspace metadata.
        project_metadata = project_metadata.with_uv_workspace_discovery(false);
    }

    by_stage::project::read_surrounding_configuration(
        &mut project_metadata,
        &project_path,
        &system,
    )?;

    // the answer this command exists to produce may already exist, in a server that has been
    // holding this project open. what comes back is only ever the answer this process would
    // have computed — see `by_project_server` for what that costs and what it refuses
    let mut db = by_stage::project::project_database(project_metadata, system)?;

    let project = db.project();

    if matches!(mode, MainLoopMode::UpdateBaseline) && project.settings(&db).baseline().is_none() {
        return Err(anyhow!(
            "`--update-baseline` requires a baseline path from `--baseline` or configuration"
        ));
    }

    project.set_verbose(&mut db, verbosity >= VerbosityLevel::Verbose);
    project.set_force_exclude(&mut db, force_exclude);

    if !check_paths.is_empty() {
        project.set_included_paths(&mut db, check_paths);
    }

    // the answer this command exists to produce may already exist, in a server that has been
    // holding this project open. asked here rather than earlier because what decides whether
    // the server may answer is what *this* database resolved — see `by_project_server`
    let ineligible = if no_server {
        Some(by_project_server::Ineligible::Disabled)
    } else if watch {
        Some(by_project_server::Ineligible::Watch)
    } else if !matches!(mode, MainLoopMode::Check) {
        Some(by_project_server::Ineligible::Fixing)
    } else if check_paths_given {
        Some(by_project_server::Ineligible::Paths)
    } else if memory_report.is_some() {
        Some(by_project_server::Ineligible::MemoryReport)
    } else {
        None
    };

    if let Some(exit_status) = by_project_server::check(&db, &cwd, printer, ineligible) {
        return Ok(if exit_zero {
            ExitStatus::Success
        } else {
            exit_status
        });
    }

    // Disabling LRU only assumes that the database is short-lived; unlike freezing below, it does
    // not require immutable inputs.
    if !watch {
        ruff_db::disable_lru(&mut db);
    }

    // The CLI never opens files, so this is safe even where the freeze below isn't
    db.freeze_open_files();

    // A one-shot check never mutates these heavily read inputs, so freezing them avoids recording
    // unnecessary Salsa dependencies. Watch mode updates inputs incrementally, fix modes apply
    // source-text overrides, and memory reports measure the database without this optimization, so
    // they must keep the inputs mutable.
    if !watch && matches!(mode, MainLoopMode::Check) && memory_report.is_none() {
        db.freeze();
    }

    let (main_loop, main_loop_cancellation_token) = MainLoop::new(mode, printer, progress);

    // Listen to Ctrl+C and abort the watch mode.
    let main_loop_cancellation_token = Mutex::new(Some(main_loop_cancellation_token));
    ctrlc::set_handler(move || {
        let mut lock = main_loop_cancellation_token.lock().unwrap();

        if let Some(token) = lock.take() {
            token.stop();
        }
    })?;

    let exit_status = main_loop.run(&mut db, watch)?;
    tracing::debug!("Exiting main loop");

    let mut stdout = printer.stream_for_requested_summary().lock();
    match memory_report.as_deref() {
        Some("short") => write!(stdout, "{}", db.salsa_memory_dump().display_short())?,
        Some("full") => write!(stdout, "{}", db.salsa_memory_dump().display_full())?,
        Some("json") => writeln!(stdout, "{}", db.salsa_memory_dump().to_json())?,
        Some(other) => {
            tracing::warn!(
                "Unknown value for `TY_MEMORY_REPORT`: `{other}`. \
                Valid values are `short`, `full`, and `json`."
            );
        }
        None => {}
    }

    db.forget_storage_on_exit();

    if matches!(exit_status, ExitStatus::Interrupted) {
        return Ok(ExitStatus::Interrupted);
    }

    if exit_zero {
        Ok(ExitStatus::Success)
    } else {
        Ok(exit_status)
    }
}

#[derive(Copy, Clone)]
pub enum ExitStatus {
    /// The command completed successfully.
    Success = 0,

    /// Checking was successful but there were errors, or executable discovery found no match.
    Failure = 1,

    /// The command failed due to an invocation error (e.g. the current directory no longer exists, incorrect CLI arguments, ...)
    Error = 2,

    /// Internal ty error (panic, or any other error that isn't due to the user using the
    /// program incorrectly or transient environment errors).
    InternalError = 101,

    /// Checking was interrupted by Ctrl+C.
    Interrupted = 130,
}

impl ExitStatus {
    const fn is_internal_error(self) -> bool {
        matches!(self, ExitStatus::InternalError)
    }
}

impl Termination for ExitStatus {
    fn report(self) -> ExitCode {
        ExitCode::from(self as u8)
    }
}

struct MainLoop {
    mode: MainLoopMode,

    /// Sender that can be used to send messages to the main loop.
    sender: crossbeam_channel::Sender<MainLoopMessage>,

    /// Receiver for the messages sent **to** the main loop.
    receiver: crossbeam_channel::Receiver<MainLoopMessage>,

    /// The file system watcher, if running in watch mode.
    watcher: Option<ProjectWatcher>,

    /// Progress for the current synchronization batch, cleared before checking starts.
    sync_progress: Option<SyncProgress>,

    /// Shared with tracing so warnings can be printed above active progress bars.
    progress: indicatif::MultiProgress,

    /// Interface for displaying information to the user.
    printer: Printer,

    /// Cancellation token that gets set by Ctrl+C.
    /// Used for long-running operations on the main thread. Operations on background threads
    /// use Salsa's cancellation mechanism.
    cancellation_token: CancellationToken,
}

impl MainLoop {
    fn new(
        mode: MainLoopMode,
        printer: Printer,
        progress: indicatif::MultiProgress,
    ) -> (Self, MainLoopCancellationToken) {
        let (sender, receiver) = crossbeam_channel::bounded(10);

        let cancellation_token_source = CancellationTokenSource::new();
        let cancellation_token = cancellation_token_source.token();

        (
            Self {
                mode,
                sender: sender.clone(),
                receiver,
                watcher: None,
                sync_progress: None,
                progress,
                printer,
                cancellation_token,
            },
            MainLoopCancellationToken {
                sender,
                source: cancellation_token_source,
            },
        )
    }

    fn start_watching(&mut self, db: &mut ProjectDatabase) -> Result<()> {
        tracing::debug!("Starting watch mode");
        let sender = self.sender.clone();
        let watcher = watch::directory_watcher(move |event| {
            sender.send(MainLoopMessage::ApplyChanges(event)).unwrap();
        })?;

        self.watcher = Some(ProjectWatcher::new(watcher, db));
        Ok(())
    }

    fn run(mut self, db: &mut ProjectDatabase, watch: bool) -> Result<ExitStatus> {
        tracing::debug!("Starting main loop");

        let mut revision = 0u64;
        let uv_sync_wakeups = db.uv_environments().sync_wakeups();
        let (check_sender, check_receiver) = crossbeam_channel::bounded(1);

        self.spawn_indexing_task(db);

        // Apply all queued changes before starting a pending check because every applied change
        // cancels the running check.
        while let Ok(message) = crossbeam_channel::select_biased! {
            recv(uv_sync_wakeups) -> wakeup => {
                wakeup.map(|()| MainLoopMessage::PollUvEnvironments)
            }
            recv(self.receiver) -> message => message,
            recv(check_receiver) -> request => request.map(|()| MainLoopMessage::CheckWorkspace),
        } {
            match message {
                MainLoopMessage::ProjectIndexed => {
                    if watch {
                        self.start_watching(db)?;
                    }
                    let scripts = db.project().scripts_to_synchronize(db);
                    self.synchronize_scripts(db, &scripts);
                    request_check(&check_sender);
                }
                MainLoopMessage::CheckWorkspace => {
                    // Synchronization may have started after this request was queued.
                    if db.uv_environments().has_pending_synchronizations() {
                        tracing::debug!("Deferring check until uv synchronization completes");
                        continue;
                    }
                    self.sync_progress = None;
                    let db = db.clone();
                    let sender = self.sender.clone();
                    let progress = self.progress.clone();
                    let mode = self.mode;

                    // Spawn a new task that checks the project. This needs to be done in a separate thread
                    // to prevent blocking the main loop here.
                    rayon::spawn(move || {
                        match salsa::Cancelled::catch(|| {
                            let mut reporter = IndicatifReporter::new(progress);
                            db.check_with_reporter(&mut reporter);
                            let diagnostics = reporter.into_sorted_diagnostics(&db);
                            match mode {
                                MainLoopMode::Check => {
                                    by_stage::emit::with_helper_name_clashes(&db, diagnostics)
                                }
                                // nothing fixes these, and neither an ignore comment nor a
                                // baseline silences one
                                MainLoopMode::Fix(_) | MainLoopMode::UpdateBaseline => diagnostics,
                            }
                        }) {
                            Ok(result) => {
                                // Send the result back to the main loop for printing.
                                sender
                                    .send(MainLoopMessage::CheckCompleted { result, revision })
                                    .unwrap();
                            }
                            Err(cancelled) => {
                                tracing::debug!("Check has been cancelled: {cancelled:?}");
                            }
                        }
                    });
                    tracing::debug!("Waiting for next main loop message.");
                    continue;
                }
                MainLoopMessage::CheckCompleted {
                    result,
                    revision: check_revision,
                } => {
                    if check_revision != revision {
                        tracing::debug!(
                            "Discarding check result for outdated revision: \
                            current: {revision}, result revision: {check_revision}"
                        );
                        continue;
                    }

                    if db.project().files(db).is_empty() {
                        tracing::warn!("No python files found under the given path(s)");
                    }

                    let mut result = result;
                    if !matches!(self.mode, MainLoopMode::UpdateBaseline) {
                        retain_visible_diagnostics(&mut result);
                    }

                    let result = match self.mode {
                        MainLoopMode::Check => {
                            // TODO: We should have an official flag to silence workspace diagnostics.
                            if std::env::var("TY_MEMORY_REPORT").as_deref() == Ok("json") {
                                return Ok(ExitStatus::Success);
                            }

                            self.write_diagnostics(db, &result, None)?;

                            if self.cancellation_token.is_cancelled() {
                                Err(Canceled)
                            } else {
                                Ok(result)
                            }
                        }
                        MainLoopMode::Fix(mode) => {
                            // both of these rewrite a file through its python tokens, so a
                            // diagnostic on a file that is not python is reported unchanged
                            // rather than fixed
                            let (result, other_language) = split_other_language(db, result);

                            let result = match mode {
                                FixMode::AddIgnore => {
                                    suppress_all_diagnostics(db, result, &self.cancellation_token)
                                }
                                FixMode::ApplyFixes => fix_all_diagnostics(
                                    db,
                                    result,
                                    Applicability::Safe,
                                    &self.cancellation_token,
                                ),
                            };

                            if let Ok(mut result) = result {
                                result.diagnostics.extend(other_language);
                                result.diagnostics.sort_by(|left, right| {
                                    left.rendering_sort_key(db)
                                        .cmp(&right.rendering_sort_key(db))
                                });
                                retain_visible_diagnostics(&mut result.diagnostics);
                                let fixed_diagnostics = match mode {
                                    FixMode::AddIgnore => None,
                                    FixMode::ApplyFixes => Some(result.count),
                                };
                                self.write_diagnostics(db, &result.diagnostics, fixed_diagnostics)?;

                                let terminal_settings = db.project().settings(db).terminal();
                                let is_human_readable =
                                    terminal_settings.output_format.is_human_readable();

                                if is_human_readable {
                                    match mode {
                                        FixMode::AddIgnore => {
                                            writeln!(
                                                self.printer.stream_for_failure_summary(),
                                                "Added {} ignore comment{}",
                                                result.count,
                                                if result.count > 1 { "s" } else { "" }
                                            )?;
                                        }
                                        FixMode::ApplyFixes => {}
                                    }
                                }

                                Ok(result.diagnostics)
                            } else {
                                Err(Canceled)
                            }
                        }
                        MainLoopMode::UpdateBaseline => {
                            let settings = db.project().settings(db);
                            let Some(baseline_path) = settings.baseline() else {
                                return Err(anyhow!(
                                    "`--update-baseline` requires a baseline path from `--baseline` or configuration"
                                ));
                            };
                            let result = ty_project::baseline::write(db, baseline_path, result)?;
                            if !result.diagnostics.is_empty() {
                                self.write_diagnostics(db, &result.diagnostics, None)?;
                            }

                            if settings.terminal().output_format.is_human_readable() {
                                let count = result.count;
                                writeln!(
                                    self.printer.stream_for_requested_summary(),
                                    "Updated baseline `{baseline_path}` with {count} diagnostic{}.",
                                    if count == 1 { "" } else { "s" }
                                )?;
                            }
                            Ok(result.diagnostics)
                        }
                    };

                    let exit_status = match result.as_deref() {
                        Ok([]) => ExitStatus::Success,
                        Ok(diagnostics) => {
                            let terminal_settings = db.project().settings(db).terminal();
                            exit_status_from_diagnostics(diagnostics, terminal_settings)
                        }
                        Err(Canceled) => ExitStatus::Interrupted,
                    };

                    if exit_status.is_internal_error() {
                        tracing::warn!(
                            "A fatal error occurred while checking some files. \
                            Not all project files were analyzed. \
                            See the diagnostics list above for details."
                        );
                    }

                    if self.watcher.is_some() {
                        continue;
                    }

                    return Ok(exit_status);
                }

                MainLoopMessage::PollUvEnvironments => {
                    let environments = db.uv_environments().clone();
                    let changes = environments.poll_sync(db);
                    if !changes.is_empty() {
                        revision += 1;
                    }
                    if let Some(project_change) = changes.project {
                        if matches!(
                            project_change,
                            ProjectReloadResult::Changed {
                                files_changed: true,
                            }
                        ) {
                            let scripts = db.project().scripts_to_synchronize(db);
                            self.synchronize_scripts(db, &scripts);
                        }
                    }
                    if !changes.is_empty()
                        && let Some(watcher) = self.watcher.as_mut()
                    {
                        watcher.update(db);
                    }
                    request_check(&check_sender);
                }

                MainLoopMessage::ApplyChanges(changes) => {
                    revision += 1;
                    // Automatically cancels any pending queries and waits for them to complete.
                    let result = db.apply_changes(&changes);
                    self.synchronize_environments(db, &result)?;

                    if let Some(watcher) = self.watcher.as_mut() {
                        watcher.update(db);
                    }

                    request_check(&check_sender);
                }
                MainLoopMessage::Exit => {
                    // Cancel any pending queries and wait for them to complete.
                    db.trigger_cancellation();
                    return Ok(ExitStatus::Interrupted);
                }
            }

            tracing::debug!("Waiting for next main loop message.");
        }

        Ok(ExitStatus::Success)
    }

    /// Every CLI check needs the file index. Build it in the background so the main loop
    /// can handle Ctrl-C while walking the check paths.
    fn spawn_indexing_task(&self, db: &ProjectDatabase) {
        let db = db.clone();
        let sender = self.sender.clone();
        let progress = self.progress.clone();
        rayon::spawn(move || {
            let reporter = IndicatifReporter::new(progress);
            reporter.start_indexing();
            let indexed = salsa::Cancelled::catch(|| db.project().files(&db));
            // Indicatif skips terminal cleanup while unwinding.
            drop(reporter);
            if indexed.is_err() {
                // On Ctrl-C, the main loop is already handling `Exit` and waiting
                // for this worker to release its database handle.
                return;
            }
            let _ = sender.send(MainLoopMessage::ProjectIndexed);
        });
    }

    fn synchronize_environments(
        &mut self,
        db: &mut ProjectDatabase,
        changes: &ChangeResult,
    ) -> Result<()> {
        // Keep active progress visible after clearing the previous check's output.
        self.progress.suspend(Printer::clear_screen)?;

        let project_path = changes.project_sync_path();
        let scripts = changes.scripts_to_synchronize(db);
        if project_path.is_none() && scripts.is_empty() {
            return Ok(());
        }

        let progress = self
            .sync_progress
            .get_or_insert_with(|| SyncProgress::new(self.progress.clone()));

        if let Some(project_path) = project_path {
            db.uv_environments()
                .request_project_sync(db, project_path, &|db, project| {
                    progress.for_project(db, project)
                });
        }
        self.synchronize_scripts(db, &scripts);
        Ok(())
    }

    fn synchronize_scripts(&mut self, db: &mut ProjectDatabase, scripts: &[File]) {
        let environments = db.uv_environments().clone();

        if scripts.is_empty() {
            return;
        }

        let progress = self
            .sync_progress
            .get_or_insert_with(|| SyncProgress::new(self.progress.clone()));

        for &file in scripts {
            environments.request_sync(
                db,
                file,
                ScriptEnvironmentAvailability::Pending,
                &|db, file| progress.for_script(db, file),
            );
        }
    }

    fn write_diagnostics(
        &self,
        db: &ProjectDatabase,
        diagnostics: &[Diagnostic],
        fixed_diagnostics: Option<usize>,
    ) -> anyhow::Result<()> {
        let terminal_settings = db.project().settings(db).terminal();
        let is_human_readable = terminal_settings.output_format.is_human_readable();

        {
            let stdout = self.printer.stream_for_details().lock();

            // Only render diagnostics if they're going to be displayed, since doing
            // so is expensive.
            if stdout.is_enabled() {
                let mut stdout = BufWriter::new(stdout);
                let display_config = DisplayDiagnosticConfig::new("ty")
                    .color(colored::control::SHOULD_COLORIZE.should_colorize())
                    .with_cancellation_token(Some(self.cancellation_token.clone()))
                    .context(0);

                write!(
                    stdout,
                    "{}",
                    terminal_settings
                        .output_format
                        .display(db, &display_config, diagnostics)
                )?;
                stdout.flush()?;
            }
        }

        write_summary(
            self.printer,
            diagnostics.len(),
            is_human_readable,
            fixed_diagnostics,
            self.cancellation_token.is_cancelled(),
        )
    }
}

/// Writes the line that says how a check came out, after its diagnostics.
///
/// Shared with the [project server](crate::by_project_server) path, which renders its
/// diagnostics elsewhere but has to summarize them the same way — the wording of "how did
/// that go" belongs to the command, not to whoever computed the answer.
///
/// `cancelled` suppresses the count but not the sentence for a project with nothing wrong
/// with it: a run interrupted before it finished counting cannot say how many there were, but
/// a fix run that removed everything and was then interrupted still removed everything.
pub(crate) fn write_summary(
    printer: Printer,
    diagnostics: usize,
    is_human_readable: bool,
    fixed_diagnostics: Option<usize>,
    cancelled: bool,
) -> anyhow::Result<()> {
    // nothing left and nothing fixed, which is the only outcome with its own sentence
    if diagnostics == 0 && fixed_diagnostics.is_none_or(|fixed| fixed == 0) {
        if is_human_readable {
            writeln!(
                printer.stream_for_success_summary(),
                "{}",
                "All checks passed!".green().bold()
            )?;
        }
        return Ok(());
    }

    // a check that was interrupted did not finish counting, so it has no total to report
    if cancelled || !is_human_readable {
        return Ok(());
    }

    if let Some(fixed) = fixed_diagnostics {
        let total = fixed + diagnostics;
        writeln!(
            printer.stream_for_failure_summary(),
            "Found {total} diagnostic{} \
            ({fixed} fixed, {diagnostics} remaining).",
            if total == 1 { "" } else { "s" }
        )?;
    } else {
        writeln!(
            printer.stream_for_failure_summary(),
            "Found {} diagnostic{}",
            diagnostics,
            if diagnostics > 1 { "s" } else { "" }
        )?;
    }

    Ok(())
}

#[derive(Copy, Clone, Debug)]
enum MainLoopMode {
    Check,
    Fix(FixMode),
    UpdateBaseline,
}

#[derive(Copy, Clone, Debug)]
enum FixMode {
    AddIgnore,
    ApplyFixes,
}

/// Split `diagnostics` into the python ones and the ones a registered
/// [`ty_project::ProjectChecker`] owns the file of.
///
/// Everything that rewrites a file — applying a fix, adding an ignore comment —
/// works through the file's python tokens, and the second group has none.
fn split_other_language(
    db: &ProjectDatabase,
    diagnostics: Vec<Diagnostic>,
) -> (Vec<Diagnostic>, Vec<Diagnostic>) {
    let Some(checker) = db.project_checker() else {
        return (diagnostics, Vec::new());
    };

    diagnostics.into_iter().partition(|diagnostic| {
        let owned = diagnostic
            .primary_span_ref()
            .and_then(|span| match span.file() {
                UnifiedFile::Ty(file) => file.path(db).as_system_path(),
                UnifiedFile::Ruff(_) => None,
            })
            .is_some_and(|path| checker.owns(db, path));

        !owned
    })
}

fn exit_status_from_diagnostics(
    diagnostics: &[Diagnostic],
    terminal_settings: &TerminalSettings,
) -> ExitStatus {
    let mut max_severity = None;
    let mut io_error = false;

    for diagnostic in diagnostics {
        max_severity = max_severity.max(Some(diagnostic.severity()));
        io_error = io_error || matches!(diagnostic.id(), DiagnosticId::Io);
    }

    exit_status_from_summary(max_severity, io_error, terminal_settings.error_on_warning)
}

/// The status a check exits with, from what it found.
///
/// Separate from the diagnostics themselves so that the [project
/// server](crate::by_project_server) path decides it here too: that path never holds the
/// diagnostics — they are rendered where they were computed — but the rules for turning them
/// into an exit code belong to the command either way.
pub(crate) fn exit_status_from_summary(
    max_severity: Option<Severity>,
    io_error: bool,
    error_on_warning: bool,
) -> ExitStatus {
    let Some(max_severity) = max_severity else {
        return ExitStatus::Success;
    };

    if !max_severity.is_fatal() && io_error {
        return ExitStatus::Error;
    }

    match max_severity {
        Severity::Hint | Severity::Info => ExitStatus::Success,
        Severity::Warning => {
            if error_on_warning {
                ExitStatus::Failure
            } else {
                ExitStatus::Success
            }
        }
        Severity::Error => ExitStatus::Failure,
        Severity::Fatal => ExitStatus::InternalError,
    }
}

/// A progress reporter for `ty check`.
struct IndicatifReporter {
    collector: CollectReporter,

    /// Show a spinner during indexing and a file count once the number of files to check is known.
    bar: indicatif::ProgressBar,
    multi_progress: indicatif::MultiProgress,
}

impl IndicatifReporter {
    fn new(multi_progress: indicatif::MultiProgress) -> Self {
        Self {
            bar: multi_progress.add(indicatif::ProgressBar::hidden()),
            multi_progress,
            collector: CollectReporter::default(),
        }
    }

    fn start_indexing(&self) {
        if self.bar.is_hidden() {
            return;
        }

        self.bar
            .set_style(indicatif::ProgressStyle::default_spinner());
        self.bar.set_message("Indexing files");
        self.bar.enable_steady_tick(Duration::from_millis(100));
    }

    fn into_sorted_diagnostics(mut self, db: &dyn Db) -> Vec<Diagnostic> {
        std::mem::take(&mut self.collector).into_sorted(db)
    }
}

impl ty_project::ProgressReporter for IndicatifReporter {
    fn set_files(&mut self, files: usize) {
        self.collector.set_files(files);

        self.bar.set_length(files as u64);
        self.bar.set_message("Checking");
        self.bar.set_style(
            indicatif::ProgressStyle::with_template(
                "{msg:8.dim} {wide_bar:.green/dim} {pos}/{len} files",
            )
            .unwrap()
            .progress_chars("--"),
        );
        self.bar.force_draw();
    }

    fn report_checked_file(&self, db: &ProjectDatabase, file: File, diagnostics: &[Diagnostic]) {
        self.collector.report_checked_file(db, file, diagnostics);
        self.bar.inc(1);
    }

    fn report_diagnostics(&mut self, db: &ProjectDatabase, diagnostics: Vec<Diagnostic>) {
        self.collector.report_diagnostics(db, diagnostics);
    }
}

impl Drop for IndicatifReporter {
    fn drop(&mut self) {
        self.bar.finish_and_clear();
        self.multi_progress.remove(&self.bar);
    }
}

/// Shows the script count and individual uv status lines for one synchronization batch.
struct SyncProgress {
    bars: indicatif::MultiProgress,

    /// Hidden until the first script synchronization is requested.
    script_bar: indicatif::ProgressBar,
}

impl SyncProgress {
    fn new(bars: indicatif::MultiProgress) -> Self {
        let script_bar = indicatif::ProgressBar::hidden();
        script_bar.set_length(0);
        script_bar.set_message("Syncing");
        script_bar.set_style(
            indicatif::ProgressStyle::with_template(
                "{msg:8.dim} {wide_bar:.green/dim} {pos}/{len} scripts",
            )
            .unwrap()
            .progress_chars("--"),
        );
        let script_bar = bars.add(script_bar);
        Self { bars, script_bar }
    }

    fn for_project(&self, db: &dyn Db, project: Project) -> Option<Box<dyn UvSyncProgress>> {
        Some(self.start("Refreshing", format_args!("{} metadata", project.name(db)))?)
    }

    fn for_script(&self, db: &dyn Db, file: File) -> Option<Box<dyn UvSyncProgress>> {
        let path = file.path(db).as_system_path()?;
        let path = path.strip_prefix(db.project().root(db)).unwrap_or(path);
        let mut progress = self.start("Syncing", path)?;
        self.script_bar.inc_length(1);
        self.script_bar.force_draw();
        progress.completion_bar = Some(self.script_bar.clone());
        Some(progress)
    }

    fn start(&self, action: &str, target: impl Display) -> Option<Box<UvSyncProgressBar>> {
        if self.bars.is_hidden() {
            return None;
        }

        let bar = indicatif::ProgressBar::hidden();
        bar.set_style(indicatif::ProgressStyle::with_template("{wide_msg}").unwrap());
        bar.set_message(format!("   {} {target}", action.bold().cyan()));
        Some(Box::new(UvSyncProgressBar {
            bars: self.bars.clone(),
            bar,
            completion_bar: None,
        }))
    }
}

impl Drop for SyncProgress {
    fn drop(&mut self) {
        self.script_bar.finish_and_clear();
        self.bars.remove(&self.script_bar);
    }
}

struct UvSyncProgressBar {
    bars: indicatif::MultiProgress,
    bar: indicatif::ProgressBar,
    /// The shared script synchronization bar, advanced when this request completes.
    ///
    /// This reporter handles both script synchronization (`Some`) and project metadata
    /// refreshes (`None`), which do not contribute to the script count.
    completion_bar: Option<indicatif::ProgressBar>,
}

impl UvSyncProgress for UvSyncProgressBar {
    fn started(&mut self) {
        self.bar.reset();
        self.bars.insert(0, self.bar.clone());
        // There are no periodic ticks to redraw this status line if drawing is rate-limited.
        self.bar.force_draw();
    }

    fn finished(&mut self) {
        self.bar.finish_and_clear();
        self.bars.remove(&self.bar);
    }

    fn completed(self: Box<Self>) {
        if let Some(bar) = &self.completion_bar {
            bar.inc(1);
            bar.force_draw();
        }
    }
}

impl Drop for UvSyncProgressBar {
    fn drop(&mut self) {
        self.finished();
    }
}

#[derive(Debug)]
struct MainLoopCancellationToken {
    sender: crossbeam_channel::Sender<MainLoopMessage>,
    source: CancellationTokenSource,
}

impl MainLoopCancellationToken {
    fn stop(self) {
        self.source.cancel();
        self.sender.send(MainLoopMessage::Exit).unwrap();
    }
}

/// Message sent from the orchestrator to the main loop.
#[derive(Debug)]
enum MainLoopMessage {
    ProjectIndexed,
    CheckWorkspace,
    CheckCompleted {
        /// The diagnostics that were found during the check.
        result: Vec<Diagnostic>,
        revision: u64,
    },
    PollUvEnvironments,
    ApplyChanges(Vec<watch::ChangeEvent>),
    Exit,
}

fn request_check(sender: &crossbeam_channel::Sender<()>) {
    // A full channel means that a check has already been requested. Keeping one pending request
    // coalesces bursts of file changes while the main loop drains higher-priority work.
    let _ = sender.try_send(());
}

fn current_directory() -> Result<SystemPathBuf> {
    let cwd = std::env::current_dir().context("Failed to get the current working directory")?;
    SystemPathBuf::from_path_buf(cwd).map_err(|path| {
        anyhow!(
            "The current working directory `{}` contains non-Unicode characters. \
             ty only supports Unicode paths.",
            path.display()
        )
    })
}

/// Initializes the global Rayon thread pool. A positive `TY_MAX_PARALLELISM` takes
/// precedence over `RAYON_NUM_THREADS` for both file discovery and type checking.
fn setup_rayon() {
    if let Ok(value) = std::env::var(EnvVars::TY_MAX_PARALLELISM)
        && let Ok(limit) = value.parse()
    {
        ruff_db::set_max_parallelism(limit).expect("parallelism already initialized");
    }

    ThreadPoolBuilder::default()
        .num_threads(max_parallelism().get())
        .stack_size(STACK_SIZE)
        .build_global()
        .unwrap();
}
