//! the `buff` command: a launcher that runs buff inside the `by` executable beside it
//!
//! `by` carries buff as well as itself, because the two tools share most of their code. the
//! launcher finds `by` through its own path, with symlinks resolved, so a `buff` linked from
//! elsewhere (as `uv tool install` does) still finds the `by` it was installed with. a `buff`
//! copied away from its `by` cannot run
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use anyhow::Context;
use colored::Colorize;

mod launch;

/// The exit code buff gives for an error of its own, `ruff::ExitStatus::Error`.
const ERROR_EXIT_CODE: u8 = 2;

fn main() -> ExitCode {
    let error = match launch_by() {
        Ok(never) => match never {},
        Err(error) => error,
    };

    // reported as buff reports an error of its own, since to the user it is one
    #[cfg(windows)]
    colored::control::set_virtual_terminal(true).ok();
    let mut stderr = std::io::stderr().lock();
    writeln!(stderr, "{}", "buff failed".red().bold()).ok();
    for cause in error.chain() {
        writeln!(stderr, "  {} {cause}", "Cause:".bold()).ok();
    }
    ExitCode::from(ERROR_EXIT_CODE)
}

/// The `by` executable in the directory this launcher is in.
fn by_executable() -> anyhow::Result<PathBuf> {
    let launcher = std::env::current_exe().context("Failed to find the `buff` executable")?;
    // a path that cannot be resolved is not a symlink to follow (some windows drives cannot
    // resolve any path), so `by` is looked for beside it as it is
    #[expect(
        clippy::disallowed_methods,
        reason = "the launcher reads no project, so it has no `System` to go through"
    )]
    let launcher = dunce::canonicalize(&launcher).unwrap_or(launcher);
    Ok(launcher.with_file_name(format!("by{}", std::env::consts::EXE_SUFFIX)))
}

/// The context of a failure to run `by`.
fn run_error(by: &std::path::Path) -> String {
    format!(
        "Failed to run `{}`: `buff` runs inside the `by` installed beside it",
        by.display()
    )
}

/// Replace this process with `by`, so that signals, the exit code and the terminal are buff's
/// own. It returns only if `by` could not be run.
#[cfg(unix)]
fn launch_by() -> anyhow::Result<std::convert::Infallible> {
    use std::os::unix::process::CommandExt;

    let by = by_executable()?;
    let error = Command::new(&by)
        .arg(launch::RUN_BUFF)
        .args(std::env::args_os())
        .exec();
    Err(error).with_context(|| run_error(&by))
}

/// Run `by` and exit with its exit code. Windows cannot replace a running process, so the
/// launcher waits for `by` instead, tied to it so that killing the launcher kills `by` too.
#[cfg(windows)]
fn launch_by() -> anyhow::Result<std::convert::Infallible> {
    use std::os::windows::process::CommandExt;

    let by = by_executable()?;
    // the command line as `buff` was given it, its own name first. `by` expands its wildcards,
    // as buff always has, so a wildcard is expanded once and a quoted one is left alone, and
    // the line `by` gets is this one with only `by`'s path and `--run-buff` added: expanded
    // here, a wildcard over a large tree would outgrow the longest line windows can pass on
    let mut command = Command::new(&by);
    command
        .arg(launch::RUN_BUFF)
        .raw_arg(windows::command_line());

    windows::ignore_console_events();
    let mut child = command.spawn().with_context(|| run_error(&by))?;
    windows::end_with_launcher(&child);

    let status = child
        .wait()
        .with_context(|| format!("Failed to wait for `{}`", by.display()))?;
    // a windows exit code is 32 bits, so it is passed on through `exit` rather than `ExitCode`
    std::process::exit(status.code().unwrap_or(ERROR_EXIT_CODE.into()))
}

#[cfg(windows)]
mod windows {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    use windows_sys::Win32::Foundation::TRUE;
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    use windows_sys::Win32::System::Environment::GetCommandLineW;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows_sys::core::BOOL;

    /// This process's command line, as the system holds it, before any splitting or unquoting.
    pub(crate) fn command_line() -> OsString {
        // SAFETY: `GetCommandLineW` returns the process's command line, a string ended by a
        // nul that lives as long as the process and that nothing here writes to
        unsafe {
            let line = GetCommandLineW();
            let length = (0..).take_while(|&i| *line.add(i) != 0).count();
            OsString::from_wide(std::slice::from_raw_parts(line, length))
        }
    }

    /// Keep the launcher running through ctrl-c, ctrl-break and closing the console.
    ///
    /// The console sends these to `by` as well, which ends on them as buff always has, and
    /// the launcher stays to exit with the code `by` exits with.
    pub(crate) fn ignore_console_events() {
        unsafe extern "system" fn ignore(_event: u32) -> BOOL {
            TRUE
        }
        // a handler that cannot be added leaves the launcher ending on ctrl-c, which ends `by`
        // with it (see `end_with_launcher`)
        // SAFETY: `ignore` has the signature the call requires, and it is never removed
        unsafe {
            SetConsoleCtrlHandler(Some(ignore), TRUE);
        }
    }

    /// Put `by` in a job that the system ends when the launcher exits.
    ///
    /// Killing the launcher, as a timeout or an editor stopping `buff server` does, then
    /// kills `by` with it, as killing the single `buff` process did. The processes `by` starts
    /// are left out of the job. If the job cannot be made, `by` runs outside one.
    pub(crate) fn end_with_launcher(child: &Child) {
        // SAFETY: the information passed is a valid `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` of
        // the size given, and `child`'s handle is open for as long as `child` is. the job's
        // handle is never closed: the system closes it when the launcher exits, which is what
        // ends the job
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return;
            }
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "the limits are a fixed size of a few hundred bytes at most"
            )]
            let size = size_of_val(&limits) as u32;
            if SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size,
            ) != 0
            {
                AssignProcessToJobObject(job, child.as_raw_handle());
            }
        }
    }
}
