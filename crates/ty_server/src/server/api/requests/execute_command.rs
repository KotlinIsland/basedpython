use crate::capabilities::SupportedCommand;
use crate::server;
use crate::server::api::LSPResult;
use crate::server::api::RequestHandler;
use crate::server::api::traits::SyncRequestHandler;
use crate::session::client::Client;
use crate::session::{Session, chosen_environment};
use lsp_server::ErrorCode;
use lsp_types::ExecuteCommandRequest;
use lsp_types::{self as types, MessageType};
use ruff_db::system::{Command, SystemPath, SystemPathBuf};
use std::fmt::{self, Write};
use std::io::{BufRead as _, BufReader, Read};
use std::str::FromStr;
use std::sync::{Mutex, PoisonError};
use ty_ide::{AddDependency, DependencyTarget};
use ty_module_resolver::ModuleResolveMode;
use ty_project::Db as _;

pub(crate) struct ExecuteCommand;

impl RequestHandler for ExecuteCommand {
    type RequestType = ExecuteCommandRequest;
}

impl SyncRequestHandler for ExecuteCommand {
    fn run(
        session: &mut Session,
        client: &Client,
        params: types::ExecuteCommandParams,
    ) -> server::Result<Option<serde_json::Value>> {
        let command = SupportedCommand::from_str(&params.command)
            .with_failure_code(ErrorCode::InvalidParams)?;

        match command {
            SupportedCommand::Debug => Ok(Some(serde_json::Value::String(
                debug_information(session).with_failure_code(ErrorCode::InternalError)?,
            ))),
            SupportedCommand::RunManage => {
                let arguments: ManageArguments = params
                    .arguments
                    .into_iter()
                    .flatten()
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("`{}` takes one argument", params.command))
                    .and_then(|argument| Ok(serde_json::from_value(argument)?))
                    .with_failure_code(ErrorCode::InvalidParams)?;

                run_manage(session, client, arguments)
                    .with_failure_code(ErrorCode::InternalError)?;

                Ok(None)
            }
            SupportedCommand::AddDependency => {
                let arguments: AddDependencyArguments = params
                    .arguments
                    .into_iter()
                    .flatten()
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("`{}` takes one argument", params.command))
                    .and_then(|argument| Ok(serde_json::from_value(argument)?))
                    .with_failure_code(ErrorCode::InvalidParams)?;

                add_dependency(session, client, &arguments)
                    .with_failure_code(ErrorCode::InvalidParams)?;

                Ok(None)
            }
        }
    }
}

/// What a `ty.addDependency` is asked to add.
///
/// This is the wire form of [`ty_ide::AddDependency`], which the command line is
/// then built from: the arguments arrive from the client, so the server states
/// what it will run rather than being handed one to run.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
struct AddDependencyArguments {
    /// The project to add the dependency to, which is the directory uv is run in.
    root: String,
    /// The distribution to add.
    distribution: String,
    /// The extra it is added to, if it is added to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    extra: Option<String>,
    /// The dependency group it is added to, if it is added to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group: Option<String>,
}

/// The command that asks the server to add `add`, for a code action to carry.
pub(crate) fn add_dependency_command(title: &str, add: &AddDependency) -> types::Command {
    let arguments = serde_json::to_value(AddDependencyArguments::new(add))
        .expect("add dependency arguments to be serializable");

    types::Command {
        title: title.to_string(),
        command: SupportedCommand::AddDependency.identifier().to_string(),
        arguments: Some(vec![arguments]),
        tooltip: None,
    }
}

impl AddDependencyArguments {
    fn new(add: &AddDependency) -> Self {
        let (extra, group) = match &add.target {
            DependencyTarget::Project => (None, None),
            DependencyTarget::Extra(extra) => (Some(extra.clone()), None),
            DependencyTarget::Group(group) => (None, Some(group.clone())),
        };

        Self {
            root: add.root.to_string(),
            distribution: add.distribution.clone(),
            extra,
            group,
        }
    }

    /// The dependency these name, or an error if they name none that uv could add.
    fn to_add_dependency(&self) -> crate::Result<AddDependency> {
        // a name is uv's to resolve, but it is also the one part of the command
        // line that comes from the client, and an argument that could be read as
        // a flag is not a distribution under any packaging standard
        if self.distribution.is_empty()
            || !self.distribution.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
            })
        {
            return Err(anyhow::anyhow!(
                "`{}` is not a distribution name",
                self.distribution
            ));
        }

        let target = match (&self.extra, &self.group) {
            (Some(extra), None) => DependencyTarget::Extra(extra.clone()),
            (None, Some(group)) => DependencyTarget::Group(group.clone()),
            (None, None) => DependencyTarget::Project,
            (Some(_), Some(_)) => {
                return Err(anyhow::anyhow!(
                    "a dependency is added to an extra or to a group, not to both"
                ));
            }
        };

        Ok(AddDependency {
            root: SystemPathBuf::from(self.root.clone()),
            distribution: self.distribution.clone(),
            target,
        })
    }
}

/// Declares and installs a dependency by running `uv add`, reporting through
/// `window/logMessage`.
///
/// The install is the point: the action this comes from is offered on an import
/// that doesn't resolve, and writing the requirement into `pyproject.toml` alone
/// would leave it not resolving. Once uv is done the projects are re-read, so the
/// diagnostic goes away without the editor having to notice the environment
/// changed underneath it.
fn add_dependency(
    session: &Session,
    client: &Client,
    arguments: &AddDependencyArguments,
) -> crate::Result<()> {
    let add = arguments.to_add_dependency()?;

    // the root names a project of this session's, not any directory a client
    // cares to send: uv is being run in it
    let is_project_root = session
        .project_dbs()
        .any(|db| db.project().root(db) == &*add.root);
    if !is_project_root {
        return Err(anyhow::anyhow!("`{}` is not a project of ty's", add.root));
    }

    let system = session.system();
    let uv = ty_project::uv::executable(system)
        .map_err(|error| anyhow::anyhow!("`uv add` cannot be run: {error}"))?;
    let executor = system
        .command_executor()
        .ok_or_else(|| anyhow::anyhow!("this system cannot run commands"))?
        .dyn_clone();

    let mut command = Command::new(uv.into_string());
    command.args(add.arguments()).current_dir(&add.root);

    let line = format!("uv {}", add.arguments().join(" "));
    let client = client.clone();

    // adding a dependency resolves and downloads, so it is not something to hold
    // the server still for
    std::thread::Builder::new()
        .name("ty:uv".to_string())
        .spawn(move || {
            log(&client, MessageType::Info, format!("running {line}"));

            match executor.execute(command) {
                Ok(output) => {
                    // uv reports its progress and its failures on stderr
                    for stream in [&output.stdout, &output.stderr] {
                        let text = String::from_utf8_lossy(stream);
                        if !text.trim().is_empty() {
                            log(&client, MessageType::Info, text.trim_end().to_string());
                        }
                    }

                    if output.status.success() {
                        log(&client, MessageType::Info, format!("{line} succeeded"));
                        client.rescan_projects();
                    } else {
                        tracing::error!("{line} failed ({})", output.status);
                        client.show_error_message(format!("{line} failed ({})", output.status));
                    }
                }
                Err(error) => {
                    tracing::error!("{line} could not be started: {error}");
                    client.show_error_message(format!("{line} could not be started: {error}"));
                }
            }
        })?;

    Ok(())
}

/// What a `ty.runManageCommand` is asked to run.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
struct ManageArguments {
    /// the `manage.py` the lens was offered for, which is the one run: a session can hold
    /// several projects, each with a `manage.py` of its own
    manage: String,
    /// The arguments to `manage.py`, the subcommand first.
    arguments: Vec<String>,
}

/// the command that asks the server to run `manage` with `arguments`, for a lens to carry
pub(crate) fn manage_command(
    title: String,
    manage: &SystemPath,
    arguments: Vec<String>,
) -> types::Command {
    let arguments = serde_json::to_value(ManageArguments {
        manage: manage.to_string(),
        arguments,
    })
    .expect("management command arguments to be serializable");

    types::Command {
        title,
        command: SupportedCommand::RunManage.identifier().to_string(),
        arguments: Some(vec![arguments]),
        tooltip: None,
    }
}

/// Django management commands that must not be run this way.
///
/// A command the server spawns has no terminal: its output is a log the client
/// appends to, there is no stdin to type into and no way to interrupt it. That is
/// fine for a command that runs and finishes, and wrong for one that expects to
/// own a terminal — a `runserver` would run until the editor was closed with no
/// way to stop it, and a `shell` would sit waiting for input that can never
/// arrive. Neither is offered by any lens; this is what keeps a client that asks
/// for one anyway from being left with a process it cannot reach. The refusal
/// hands back the command line instead, so a client that wants to open a terminal
/// of its own has what to put in it.
const TERMINAL_COMMANDS: &[&str] = &["runserver", "shell", "dbshell", "createsuperuser"];

/// The management commands a lens offers, and so the only ones this will run.
///
/// Spawning a process is the one thing the server does that reaches outside
/// itself, so what it will spawn is stated rather than inferred: a command
/// nothing offered is refused. Django's own set includes `flush` and
/// `sqlflush`, and a project can add whatever it likes to it, so "anything but
/// the few we know are wrong" is a much larger promise than this needs to make.
const OFFERED_COMMANDS: &[&str] = &["test", "makemigrations", "migrate", "sqlmigrate"];

/// runs the project's `manage.py` through `by run`
///
/// its output goes to `window/logMessage`, all of it, and its outcome to
/// `window/showMessage` once it has finished — succeeded or failed, with the last line
/// it wrote — so that whoever clicked the lens sees what came of it. the click is answered
/// at once, and a command that is not run is refused the same way: the reason is shown and
/// logged, since an error answer to a click is one an editor need not show anyone
///
/// the process is spawned on a thread of its own so that a command that takes a while — a test
/// suite is the whole point of this — doesn't stop the server answering anything else in the
/// meantime. what is taken from the session first, on the main loop, is [`ManageRun::new`]'s: it
/// finds the project whose `manage.py` was named among the session's, through the session's
/// cached queries, refusing there a file that is no project's `manage.py`, and reads the
/// environment the editor chose for that project
fn run_manage(session: &Session, client: &Client, arguments: ManageArguments) -> crate::Result<()> {
    let client = client.clone();
    let manage_run = match ManageRun::new(session, arguments) {
        Ok(manage_run) => manage_run,
        Err(refusal) => {
            refuse(&client, &refusal);
            return Ok(());
        }
    };

    std::thread::Builder::new()
        .name("ty:manage".to_string())
        .spawn(move || match manage_run.plan() {
            Ok(plan) => plan.run(&client),
            Err(refusal) => refuse(&client, &refusal),
        })?;

    Ok(())
}

/// shows and logs why a management command was not run, with every cause it has
fn refuse(client: &Client, refusal: &anyhow::Error) {
    let message = format!("{refusal:#}");
    log(client, MessageType::Error, message.clone());
    client.show_error_message(message);
}

/// what a management command is run with, taken from the session before the thread that
/// runs it starts
struct ManageRun {
    /// the arguments to `manage.py`, the subcommand first
    arguments: Vec<String>,
    /// whether the client trusts the workspace's files, `manage.py` and whatever it imports
    /// among them
    trusted: bool,
    /// the environment the editor chose for the project, which `by run` cannot find for itself
    chosen_environment: Option<SystemPathBuf>,
    /// the source roots the editor named for the project, which `by run` is told as it is
    /// told the environment
    source_roots: Vec<SystemPathBuf>,
    /// the `by` this server is, if it was started as one
    by: Option<std::path::PathBuf>,
    manage: SystemPathBuf,
    /// `manage.py`'s file name
    script: String,
    /// the directory `manage.py` is in, which the command runs in
    working_directory: SystemPathBuf,
}

impl ManageRun {
    /// what the session says about running a command through `manage.py`, or the refusal when
    /// no project of the session's has that `manage.py`
    fn new(session: &Session, arguments: ManageArguments) -> crate::Result<Self> {
        let ManageArguments { manage, arguments } = arguments;
        let manage = SystemPathBuf::from(manage);
        // the path comes from the client, and what is run is a `manage.py` the server found
        // for one of its projects, never whatever file a client names
        let db = session
            .project_dbs()
            .find(|&db| {
                ty_ide::django_manage_script(db)
                    .is_some_and(|script| script.path(db).as_system_path() == Some(&*manage))
            })
            .ok_or_else(|| {
                anyhow::anyhow!("`{manage}` is not the `manage.py` of a project of this session's")
            })?;

        // django resolves its settings, its apps and its templates relative to the
        // directory `manage.py` sits in, which is why it is run from there rather than
        // from wherever the editor happens to have been started
        let working_directory = manage
            .parent()
            .ok_or_else(|| anyhow::anyhow!("`{manage}` is not in a directory"))?
            .to_path_buf();
        let script = manage.file_name().unwrap_or("manage.py").to_string();

        Ok(Self {
            arguments,
            trusted: session.is_workspace_trusted(),
            chosen_environment: chosen_environment(db),
            source_roots: db.project().metadata(db).source_roots().to_vec(),
            by: session.by_executable().map(std::path::Path::to_path_buf),
            manage,
            script,
            working_directory,
        })
    }

    /// how the command runs, or the refusal to run it
    fn plan(&self) -> crate::Result<Plan> {
        let script = &self.script;
        let Some(subcommand) = self.arguments.first() else {
            anyhow::bail!("no management command was named");
        };
        // the command runs the workspace's own code, which the server never runs for a workspace
        // the client does not trust, as it runs nothing it analyses there
        if !self.trusted {
            anyhow::bail!(
                "`{script} {subcommand}` runs this workspace's code, which is not run \
                 in an untrusted workspace"
            );
        }

        // python never imports a `.by` module, so a project with a `.by` model run by python
        // alone has no such model: `makemigrations` finds no changes and `test` runs without
        // it. `by run` runs the command with the project's `.by` modules imported where they
        // are, so what it writes, a migration included, lands in the project, and runs a project
        // with none as python runs it. it finds the project, and the interpreter, from the
        // directory it is started in, which need not be this workspace's: a `pyproject.toml`
        // beside `manage.py` makes a project of its own. what it cannot run it says, as the
        // command's outcome
        let chosen = self.chosen_environment.as_deref();
        let command = by_run_command_line(chosen, &self.source_roots, script, &self.arguments);
        let directory = &self.working_directory;

        if TERMINAL_COMMANDS.contains(&subcommand.as_str()) {
            anyhow::bail!(
                "`{script} {subcommand}` needs a terminal, which the server cannot give it. \
                 Run it yourself in `{directory}`: `{command}`",
            );
        }
        if !OFFERED_COMMANDS.contains(&subcommand.as_str()) {
            anyhow::bail!(
                "the server only runs the management commands it offers a lens for, \
                 and `{subcommand}` is not one of them. Run it yourself in `{directory}`: \
                 `{command}`",
            );
        }

        let by = self.by.as_ref().ok_or_else(|| {
            anyhow::anyhow!(
                "`{script}` runs through `by run`, and this server was not started as a `by` it \
                 can run"
            )
        })?;
        let mut process = std::process::Command::new(by);
        process.arg("run");
        if let Some(chosen) = chosen {
            process.arg("--python").arg(chosen.as_std_path());
        }
        for root in &self.source_roots {
            process.arg("--source-root").arg(root.as_std_path());
        }
        process
            .arg(self.manage.as_std_path())
            .args(&self.arguments)
            // python buffers what it writes to stdout when that is a pipe, so a line reaches
            // the pipe when the buffer fills or the process exits, after the stderr lines
            // written since. the summary is the last line read, so each line has to reach its
            // pipe when written
            .env("PYTHONUNBUFFERED", "1")
            // the server's own stdin is the editor's connection, which a command that asks a
            // question, as `makemigrations` does about a renamed field, would read as its
            // answer
            .stdin(std::process::Stdio::null())
            .current_dir(self.working_directory.as_std_path())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        Ok(Plan {
            process,
            line: format!("{command} in {}", shell_word(directory.as_str())),
        })
    }
}

/// the command line `by run` runs a management command as, told the environment the editor chose
/// when it chose one and the source roots it named, which is what a log and a refusal name the
/// command by
fn by_run_command_line(
    chosen: Option<&SystemPath>,
    source_roots: &[SystemPathBuf],
    script: &str,
    arguments: &[String],
) -> String {
    let mut words: Vec<&str> = vec!["by", "run"];
    if let Some(chosen) = chosen {
        words.extend(["--python", chosen.as_str()]);
    }
    for root in source_roots {
        words.extend(["--source-root", root.as_str()]);
    }
    words.push(script);
    words.extend(arguments.iter().map(String::as_str));
    words
        .into_iter()
        .map(shell_word)
        .collect::<Vec<_>>()
        .join(" ")
}

/// `word` as a POSIX shell reads it back: as it is where it holds nothing a shell reads otherwise,
/// and between single quotes where it does, so that a line with a path holding a space can be run
/// as it is written
fn shell_word(word: &str) -> std::borrow::Cow<'_, str> {
    // `=` and `~` mean something to a shell at the start of a word alone
    let plain = !word.is_empty()
        && !word.starts_with(['=', '~'])
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=+@%,~".contains(c));
    if plain {
        word.into()
    } else {
        format!("'{}'", word.replace('\'', "'\\''")).into()
    }
}

/// a management command, ready to run
struct Plan {
    process: std::process::Command,
    /// the command line it is named by, with the directory it runs in
    line: String,
}

impl Plan {
    /// runs the command to its end, logging what it writes and showing what came of it
    fn run(mut self, client: &Client) {
        let line = &self.line;
        log(client, MessageType::Info, format!("running {line}"));

        match run_to_end(&mut self.process) {
            Ok((output, summary)) => {
                // django's test runner and most of its commands report on
                // stderr, so both streams are the answer rather than one
                for stream in [&output.stdout, &output.stderr] {
                    let text = String::from_utf8_lossy(stream);
                    if !text.trim().is_empty() {
                        log(client, MessageType::Info, text.trim_end().to_string());
                    }
                }

                let failed = !output.status.success();
                let (kind, outcome) = if failed {
                    (MessageType::Error, format!("failed ({})", output.status))
                } else {
                    (MessageType::Info, "succeeded".to_string())
                };
                log(client, kind, format!("{line} {outcome}"));
                client.show_message(outcome_message(line, &outcome, summary.as_deref()), kind);
            }
            Err(error) => {
                let message = format!("{line} could not be started: {error}");
                log(client, MessageType::Error, message.clone());
                client.show_error_message(message);
            }
        }
    }
}

/// what a finished command is shown as: its outcome and the last line it wrote
fn outcome_message(line: &str, outcome: &str, summary: Option<&str>) -> String {
    match summary {
        Some(summary) => format!("{line} {outcome}: {summary}"),
        None => format!("{line} {outcome}"),
    }
}

/// what `process` wrote, once it has finished, and the last line it wrote that says something
///
/// the two streams are read as they are written, since which of them ends on the summary is the
/// command's to decide: the test runner reports on stderr, `makemigrations` on stdout, and a
/// warning at startup lands on stderr ahead of either
fn run_to_end(
    process: &mut std::process::Command,
) -> std::io::Result<(std::process::Output, Option<String>)> {
    let mut child = process.spawn()?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let last_line = Mutex::new(None);
    let (stdout, stderr) = std::thread::scope(|scope| {
        let stdout = scope.spawn(|| stdout.map(|stream| read_lines(stream, &last_line)));
        let stderr = scope.spawn(|| stderr.map(|stream| read_lines(stream, &last_line)));
        (stdout.join(), stderr.join())
    });
    let output = std::process::Output {
        status: child.wait()?,
        stdout: stdout.ok().flatten().unwrap_or_default(),
        stderr: stderr.ok().flatten().unwrap_or_default(),
    };
    Ok((
        output,
        last_line
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner),
    ))
}

/// everything `stream` holds, keeping `last_line` up to date with each line that says something
fn read_lines(stream: impl Read, last_line: &Mutex<Option<String>>) -> Vec<u8> {
    let mut reader = BufReader::new(stream);
    let mut written = Vec::new();
    loop {
        let start = written.len();
        match reader.read_until(b'\n', &mut written) {
            Ok(0) | Err(_) => return written,
            Ok(_) => {
                let line = String::from_utf8_lossy(&written[start..]);
                let line = line.trim();
                if !line.is_empty() {
                    *last_line.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(line.to_owned());
                }
            }
        }
    }
}

fn log(client: &Client, kind: MessageType, message: String) {
    client.send_notification::<lsp_types::LogMessageNotification>(lsp_types::LogMessageParams {
        kind,
        message,
    });
}

/// Returns a string with detailed memory usage.
fn debug_information(session: &mut Session) -> crate::Result<String> {
    let mut buffer = String::new();

    writeln!(
        buffer,
        "Client capabilities: {:#?}",
        session.client_capabilities()
    )?;
    writeln!(
        buffer,
        "Position encoding: {:#?}",
        session.position_encoding()
    )?;
    writeln!(buffer, "Global settings: {:#?}", session.global_settings())?;
    writeln!(
        buffer,
        "Open text documents: {}",
        session.text_document_handles().count()
    )?;
    writeln!(buffer)?;

    for (root, workspace) in session.workspaces() {
        writeln!(buffer, "Workspace {root} ({})", workspace.uri())?;
        writeln!(buffer, "Settings: {:#?}", workspace.settings())?;
        writeln!(buffer)?;
    }

    for db in session.projects_mut() {
        writeln!(buffer, "Project at {}", db.project().root(db))?;
        let program = db.project().program(db);
        writeln!(buffer, "Program:")?;
        writeln!(buffer, "  python-version: {}", program.python_version(db))?;
        writeln!(buffer, "  python-platform: {}", program.python_platform(db))?;
        let mut writer = IndentingWriter {
            inner: &mut buffer,
            indent: "  ",
            at_line_start: false,
        };
        writeln!(
            writer,
            "  search-paths: {:#}",
            program
                .resolver_environment(db)
                .display_search_paths(db, ModuleResolveMode::Typing)
        )?;

        writeln!(buffer, "Settings: {:#?}", db.project().settings(db))?;
        writeln!(buffer)?;
        writeln!(
            buffer,
            "Memory report:\n{}",
            db.salsa_memory_dump().display_full()
        )?;
    }
    Ok(buffer)
}

struct IndentingWriter<'a> {
    inner: &'a mut String,
    indent: &'static str,
    at_line_start: bool,
}

impl Write for IndentingWriter<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for part in s.split_inclusive('\n') {
            if self.at_line_start {
                self.inner.write_str(self.indent)?;
            }
            self.inner.write_str(part)?;
            self.at_line_start = part.ends_with('\n');
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// what a management command's outcome is shown with: the last line it wrote
    #[test]
    fn a_commands_summary_is_its_last_line() {
        let last_line = Mutex::new(None);
        let written = b"Ran 3 tests in 0.010s\n\nFAILED (failures=1)\n\n";
        assert_eq!(read_lines(&written[..], &last_line), written);
        assert_eq!(
            last_line.lock().unwrap().as_deref(),
            Some("FAILED (failures=1)")
        );

        let last_line = Mutex::new(None);
        read_lines(&b"\n  \n"[..], &last_line);
        assert_eq!(last_line.lock().unwrap().as_deref(), None);
    }

    /// a warning at startup does not stand in for the line the command ends on, on either stream
    #[cfg(unix)]
    #[test]
    fn a_commands_summary_is_the_last_line_of_either_stream() {
        let mut process = std::process::Command::new("sh");
        process
            .args([
                "-c",
                "echo warning >&2; sleep 0.2; echo 'No changes detected'",
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let (output, summary) = run_to_end(&mut process).expect("sh runs");
        assert!(output.status.success());
        assert_eq!(output.stderr, b"warning\n");
        assert_eq!(summary.as_deref(), Some("No changes detected"));
    }

    /// a management command runs through `by run` told the environment the editor chose and the
    /// source roots it named, and is named by that command line, a path with a space quoted
    #[test]
    fn a_management_command_runs_with_the_editor_s_environment_and_source_roots() {
        let run = ManageRun {
            arguments: vec!["migrate".to_owned()],
            trusted: true,
            chosen_environment: Some(SystemPathBuf::from("/app/.venv")),
            source_roots: vec![
                SystemPathBuf::from("/app/lib"),
                SystemPathBuf::from("/my shared"),
            ],
            by: Some(std::path::PathBuf::from("/bin/by")),
            manage: SystemPathBuf::from("/app/manage.py"),
            script: "manage.py".to_owned(),
            working_directory: SystemPathBuf::from("/app"),
        };
        let plan = run.plan().expect("an offered command is planned");
        let arguments: Vec<_> = plan
            .process
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            arguments,
            [
                "run",
                "--python",
                "/app/.venv",
                "--source-root",
                "/app/lib",
                "--source-root",
                "/my shared",
                "/app/manage.py",
                "migrate",
            ]
        );
        assert_eq!(
            plan.line,
            "by run --python /app/.venv --source-root /app/lib --source-root '/my shared' \
             manage.py migrate in /app"
        );
        // what a shell reads otherwise at the start of a word, and a quote inside one
        assert_eq!(shell_word("=ls"), "'=ls'");
        assert_eq!(shell_word("~/x"), "'~/x'");
        assert_eq!(shell_word("it's"), "'it'\\''s'");
    }

    fn round_tripped(add: &AddDependency) -> crate::Result<AddDependency> {
        let command = add_dependency_command("some title", add);
        let argument = command
            .arguments
            .and_then(|arguments| arguments.into_iter().next())
            .expect("the command to carry its arguments");

        serde_json::from_value::<AddDependencyArguments>(argument)?.to_add_dependency()
    }

    fn added(target: DependencyTarget) -> AddDependency {
        AddDependency {
            root: SystemPathBuf::from("/app"),
            distribution: "numpy".to_string(),
            target,
        }
    }

    #[test]
    fn the_dependency_survives_the_round_trip_to_the_client() {
        for target in [
            DependencyTarget::Project,
            DependencyTarget::Extra("cli".to_string()),
            DependencyTarget::Group("dev".to_string()),
        ] {
            let add = added(target);
            assert_eq!(round_tripped(&add).unwrap(), add);
        }
    }

    #[test]
    fn a_distribution_that_reads_as_a_flag_is_refused() {
        // the name is the one part of the command line that comes from the
        // client, and `uv add` would take this one as an option of its own
        let add = AddDependency {
            distribution: "--directory=/somewhere".to_string(),
            ..added(DependencyTarget::Project)
        };

        assert!(round_tripped(&add).is_err());
    }

    #[test]
    fn a_dependency_in_both_an_extra_and_a_group_is_refused() {
        let arguments = AddDependencyArguments {
            root: "/app".to_string(),
            distribution: "numpy".to_string(),
            extra: Some("cli".to_string()),
            group: Some("dev".to_string()),
        };

        assert!(arguments.to_add_dependency().is_err());
    }
}
