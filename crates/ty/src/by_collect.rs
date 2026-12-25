//! `by collect-tests`: the tests pytest collects from a project, written as json for the language
//! server, which draws its test tree from them
//!
//! the project is staged as `by run` stages it, so pytest imports its `.by` modules where they are,
//! and collects them under their `.by` paths, but for what `by check` reports, which stops a `by
//! run` and not a collection: a `.by` module that cannot be read, parsed or transpiled is still a
//! module of the program, which raises, as it is imported, the error python raises for a module
//! it cannot compile, so pytest collects the project as it collects the python equivalent, and
//! reports what fails to import as its own errors. collecting imports every test module and
//! `conftest`, which runs the project's code: the server never asks for it in a workspace the
//! client does not trust
//!
//! what it writes is always one json object, at the path it was given:
//!
//! - `{"unavailable": "<why>"}` when pytest cannot be run: the interpreter cannot be found or
//!   cannot import pytest, its pytest is too old for by's plugin, or pytest stopped before it
//!   collected anything
//! - otherwise `{"items": [...], "errors": [...]}`, read by `ty_server`'s test collection, see
//!   [`BY_COLLECT_SRC`]
//!
//! it exits with `0` whenever it wrote one, whatever pytest found, and otherwise as `by` exits for
//! an error of its own
//!
//! what it prints, on its standard output and error, is what a run of pytest would: `by`'s own
//! staging output, what pytest and the project's code write as pytest collects, unbuffered so
//! that the two streams keep their order where they are one, and pytest's report of what it
//! collected. why pytest cannot be run is printed too
//!
//! nothing is written back into the project: pytest's cache goes to a directory of the run's own,
//! beside the file it writes, and so does coverage.py's data file, the reports and logs pytest and
//! the plugins best known for them open early are switched off whatever the configuration asks
//! for, and the interpreter ends once pytest has collected, before anything pytest or a plugin
//! does as a session finishes, such as writing a report or removing snapshots, runs. pytest-xdist
//! distributes nothing under `--collect-only`, so a `-n` of the project's configuration is left as
//! it is

use std::io::Read as _;
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};

use anyhow::Context as _;
use by_stage::emit::CheckGate;
use ruff_db::system::SystemPathBuf;

use crate::ExitStatus;
use crate::args::LoweringArgs;
use crate::by_commands::{
    BY_RUNNER_FILENAME, InPlaceRun, RunTarget, runner_environment, stage_in_place,
};

/// the module of the run directory the collection runs as `__main__`
pub(crate) const BY_COLLECT_FILENAME: &str = "_by_collect.py";

/// `by collect-tests`: stage the project around the working directory as `by run` does, but for
/// what `by check` reports, and have pytest collect its tests, writing what it found to `out`.
/// with `until_stdin_closes`, it leads a process group of its own, which closing its standard
/// input ends whole, pytest and what pytest started included: that is how a collection ends with
/// the language server that asked for it
pub(crate) fn cmd_collect_tests(
    out: &Path,
    python: Option<&Path>,
    until_stdin_closes: bool,
    source_roots: &[SystemPathBuf],
) -> anyhow::Result<ExitStatus> {
    let running: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
    if until_stdin_closes {
        let leads_group = process_group::lead();
        let running = running.clone();
        std::thread::Builder::new()
            .name("by:collect-stdin".to_owned())
            .spawn(move || {
                let mut buffer = [0u8; 64];
                let mut stdin = std::io::stdin();
                while matches!(stdin.read(&mut buffer), Ok(read) if read > 0) {}
                if leads_group {
                    process_group::end();
                }
                if let Ok(mut running) = running.lock()
                    && let Some(child) = running.as_mut()
                {
                    let _ = child.kill();
                }
                #[expect(
                    clippy::exit,
                    reason = "nothing of a cancelled collection is waited for, staging included"
                )]
                std::process::exit(0);
            })
            .context("could not watch for the collection being cancelled")?;
    }

    let InPlaceRun {
        cwd,
        interpreter,
        config: _,
        rebuilder: _,
        run,
        entry: _,
        head,
    } = match stage_in_place(
        None,
        // only the runner is wanted here, and nothing collected is checked as it runs
        &LoweringArgs {
            soundness: Some("none".to_owned()),
            ..LoweringArgs::default()
        },
        python,
        false,
        RunTarget::Module(Some(COLLECT_MODULE)),
        CheckGate::ParseErrorsOnly,
        source_roots,
    ) {
        Ok(Ok(run)) => run,
        // `by` refused to run the collection's own module, having said why, which is no fault of
        // the project's: staging refuses nothing of it for what `by check` reports
        Ok(Err(status)) => return Ok(status),
        Err(error) => return unavailable(out, &format!("{error:#}")),
    };

    let scratch = match out.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => tempfile::TempDir::new_in(parent),
        _ => tempfile::TempDir::new(),
    }
    .context("failed to create temp directory")?;
    let mut command = std::process::Command::new(&interpreter.path);
    runner_environment(&mut command, &run);
    command.arg(run.dir().join(BY_RUNNER_FILENAME));
    for directory in &head {
        command.arg("--path").arg(directory);
    }
    command
        .arg(COLLECT_MODULE)
        .arg(out)
        .args(["--collect-only", "-q", "--maxfail=0", "-o"])
        .arg(format!(
            "cache_dir={}",
            scratch.path().join("cache").display()
        ))
        .env_remove(ty_static::EnvVars::BY_TEST_REPORTER)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        // what python writes on standard output reaches it as it is written, in order with what
        // it writes on standard error, which is not buffered
        .env("PYTHONUNBUFFERED", "1")
        .env("COVERAGE_FILE", scratch.path().join(".coverage"))
        .current_dir(&cwd)
        .stdin(Stdio::null());
    let child = command.spawn().with_context(|| {
        format!(
            "could not run `{}`, the interpreter from {}",
            interpreter.path, interpreter.origin
        )
    });
    let child = match child {
        Ok(child) => child,
        Err(error) => return unavailable(out, &format!("{error:#}")),
    };
    let status = wait(&running, child)?;
    if !out.is_file() {
        return unavailable(
            out,
            &format!(
                "`{}` ended with {status} before pytest had collected anything",
                interpreter.path
            ),
        );
    }
    drop(scratch);
    drop(run);
    Ok(ExitStatus::Success)
}

/// waits for `child`, kept in `running` for the thread that ends it once the collection is
/// cancelled, which is told of it under the lock it waits for
fn wait(running: &Mutex<Option<Child>>, child: Child) -> anyhow::Result<std::process::ExitStatus> {
    const POLL: std::time::Duration = std::time::Duration::from_millis(20);
    let lost = || anyhow::anyhow!("the collection's process was lost");
    running.lock().map_err(|_| lost())?.replace(child);
    loop {
        let finished = match running.lock().map_err(|_| lost())?.as_mut() {
            Some(child) => child.try_wait()?,
            None => return Err(lost()),
        };
        if let Some(status) = finished {
            return Ok(status);
        }
        std::thread::sleep(POLL);
    }
}

/// the process group a collection the language server runs leads, which ends as a whole
#[cfg(unix)]
mod process_group {
    /// makes this process the leader of a process group of its own, where it is not already, and
    /// says whether it is one
    pub(super) fn lead() -> bool {
        // SAFETY: `setpgid`, `getpgrp` and `getpid` read and change nothing of this process's
        // memory
        #[expect(unsafe_code)]
        unsafe {
            libc::setpgid(0, 0);
            libc::getpgrp() == libc::getpid()
        }
    }

    /// ends every process of the group this process leads, this one among them
    pub(super) fn end() {
        // SAFETY: as for `lead`
        #[expect(unsafe_code)]
        unsafe {
            libc::killpg(libc::getpgrp(), libc::SIGKILL);
        }
    }
}

/// on windows the language server ends a collection through the job it puts it in, so all this
/// process ends of it is the interpreter it started
#[cfg(not(unix))]
mod process_group {
    pub(super) fn lead() -> bool {
        false
    }

    pub(super) fn end() {}
}

/// the module the runner runs, [`BY_COLLECT_FILENAME`] without its extension
const COLLECT_MODULE: &str = "_by_collect";

/// write that pytest cannot be run, and why, which is also said on standard error, where what the
/// collection writes is read
#[expect(
    clippy::print_stderr,
    reason = "why nothing was collected is part of what the collection writes"
)]
fn unavailable(out: &Path, reason: &str) -> anyhow::Result<ExitStatus> {
    eprintln!("the tests cannot be collected: {reason}");
    let answer = serde_json::json!({ "unavailable": reason });
    std::fs::write(out, serde_json::to_vec(&answer)?)
        .with_context(|| format!("could not write {}", out.display()))?;
    Ok(ExitStatus::Success)
}

/// the python that collects the tests, run as `__main__` by the runner with the path to write to
/// and pytest's arguments
///
/// each item pytest collects, after `pytest_collection_modifyitems` has reordered and deselected
/// them, is one row: its file's absolute `path`, its `id` after the file's node id, its `name`, the
/// collectors between the file and it as `parents`, each with its own `id`, `name` and `line`, its
/// own `line`, whether pytest collected it as a `unittest` method, and, for a function pytest
/// parametrized, its `function` and `functionId`, and its `parameterSet` where it came from one
/// written in its file: the `index` of the set, the `call` that wrote it, as its first line, its
/// column, its last line and its end column, the lines counted from 1 and the columns offsets into
/// their utf-8 text, how many arguments it was given by `positional`, the names of those it was
/// given by keyword as `keywords`, in order, and the `argument` of that call that gives the sets,
/// `1` or `"argvalues"`.
/// that is where the one parametrization made of the function was pytest's own of a `parametrize`
/// mark that call made, given the very sets it wrote out, still holding what they held. a `line`
/// is 0-based and only given where it is
/// a line of the item's file. an item is a row only when its node id, and each of its collectors',
/// is its file's node id and `::` and what comes after, so the file and the `id` put together are
/// pytest's node id. each collector that failed is an error, at the file it failed in, with the
/// line the error was raised at in that file when there is one, and so is what stopped pytest as it
/// collected. an error pytest raised itself as it applied a `parametrize` mark a call in that file
/// made, in `Metafunc.parametrize` or as it read the names the mark parametrizes, with no code of
/// the project's between, has the call as its `mark`: where it is, as a parameter set's `call`
/// is, how many arguments it was given by `positional` and the names of those it was given by
/// keyword as `keywords`. of a `.by` module, a `call` is where its transpiled python ran, which
/// is no place of the module's text, and the language server reads it as none. an error's
/// `message` is pytest's report of it. its `summary` is the error in one line, `null` where there
/// is none:
///
/// - for a collector that failed, what pytest's short test summary shows of its report, and for a
///   module that failed to import or to compile, or a `SyntaxError` the report ends with, the line
///   python writes the error as
/// - for an internal error, the line python writes its exception as
/// - for a usage error, the first line of pytest's error
///
/// what stopped pytest before it collected anything, an option it does not take or a `conftest`
/// that failed to import, is written as `unavailable`, with pytest's error first
///
/// once pytest has collected, the interpreter ends at once, so nothing pytest or a plugin does as
/// a session finishes or is unconfigured runs, but for what pytest's terminal reporter writes of
/// its own then, its report of the errors, the warnings and the count of what was collected. what
/// they write before that is switched off before it is opened: the junit report, the log file,
/// the `--debug` trace, pytest-cov's measurement, pytest-reportlog's log and pytest-html's report
pub(crate) const BY_COLLECT_SRC: &str = r#"# generated by `by collect-tests` — the tests pytest collects, as json
import json
import os
import sys
import traceback
import weakref

import _by_runner

# the oldest pytest by's plugin takes part in collecting with
_OLDEST_PYTEST = (8, 0)


def _write(out, answer):
    # written whole, or not at all: what reads it may look while it is written
    partial = out + ".partial"
    with open(partial, "w", encoding="utf-8") as handle:
        json.dump(answer, handle)
    os.replace(partial, out)


def _unavailable(out, reason):
    # pytest cannot be run, for `reason`, which is said where what the collection writes is read
    sys.stderr.write(f"the tests cannot be collected: {reason}\n")
    _write(out, {"unavailable": reason})


_OUT = sys.argv[1]

try:
    import pytest
    import _pytest.fixtures as _pytest_fixtures
    import _pytest.python as _pytest_python
    from _pytest.config import ConftestImportFailure as _ConftestImportFailure
    from _pytest.pathlib import ImportPathMismatchError as _ImportPathMismatchError
except ImportError as error:
    _unavailable(_OUT, f"pytest cannot be imported: {error}")
    sys.exit(0)

if getattr(pytest, "version_tuple", (0,)) < _OLDEST_PYTEST:
    _unavailable(
        _OUT,
        f"`by run` runs pytest {'.'.join(map(str, _OLDEST_PYTEST))} or later, "
        f"and this is pytest {pytest.__version__}",
    )
    sys.exit(0)


def _same(left, right):
    if left is None or right is None:
        return False
    return os.path.realpath(os.fspath(left)) == os.path.realpath(os.fspath(right))


def _raised_at(error, path):
    # the 0-based line of `path` that `error` was raised at, from the innermost of its frames in it
    if isinstance(error, SyntaxError) and _same(error.filename, path) and error.lineno:
        return error.lineno - 1
    for frame in reversed(traceback.extract_tb(error.__traceback__)):
        if _same(frame.filename, path) and frame.lineno:
            return frame.lineno - 1
    return None


class _Stderr:
    """standard error, with what is written to it kept: pytest writes what stops it before it
    collects, such as a `conftest` that failed to import, there and nowhere else"""

    def __init__(self, stream):
        self.stream = stream
        self.written = []

    def write(self, text):
        self.written.append(text)
        return self.stream.write(text)

    def __getattr__(self, name):
        return getattr(self.stream, name)


class _Collection:
    def __init__(self):
        self.items = []
        self.errors = []
        # whether pytest started collecting, which what stops it before that keeps it from
        self.collecting = False
        # each internal error, as its exception and as pytest reports it
        self._internal = []
        # standard error, as `_Stderr` keeps what is written to it
        self.stderr = None
        # where each collector that raised failed, by its node id
        self._failed_at = {}
        # the report pytest made of each collector that failed and the summary of it, by its node
        # id, see `pytest_make_collect_report`
        self._summaries = {}
        self._rootpath = ""
        self._config = None
        # the parser of pytest's arguments, and the usage error it raised
        self._parser = None
        self.usage_error = None

    def pytest_addoption(self, parser):
        self._parser = parser

    @pytest.hookimpl(wrapper=True, trylast=True)
    def pytest_cmdline_parse(self):
        try:
            config = yield
        except pytest.UsageError as error:
            self.usage_error = error
            raise
        # pytest's own wrapper, outside this one, opens the `--debug` file once parsing is done
        config.option.debug = None
        return config

    @pytest.hookimpl(wrapper=True)
    def pytest_load_initial_conftests(self, early_config):
        # pytest-cov starts measuring, and later writes its reports, from these options
        early_config.known_args_namespace.no_cov = True
        return (yield)

    def usage(self):
        # the usage error pytest stopped on, without the synopsis of the usage and the
        # `<prog>: error: ` argparse puts before the error
        if self.usage_error is None:
            return None
        message = "\n".join(map(str, self.usage_error.args))
        optparser = getattr(self._parser, "optparser", None)
        if optparser is not None:
            lead = optparser.format_usage() + f"{optparser.prog}: error: "
            if message.startswith(lead):
                message = message[len(lead):]
        return message.strip()

    @pytest.hookimpl(tryfirst=True)
    def pytest_configure(self, config):
        self._config = config
        self._rootpath = str(config.rootpath)
        # read by the `pytest_configure` of the junit and logging plugins, pytest-reportlog and
        # pytest-html, which open or truncate their files there, and run after this
        config.option.xmlpath = None
        config.option.log_file = os.devnull
        config.option.report_log = None
        config.option.htmlpath = None

    @pytest.hookimpl(wrapper=True)
    def pytest_cmdline_main(self):
        # a usage error the configuring raises, as a plugin's `pytest_configure` may
        try:
            return (yield)
        except pytest.UsageError as error:
            self.usage_error = error
            raise

    def stopped(self, written, code):
        # why pytest collected nothing: the usage error it stopped on, the internal error, or what
        # it wrote on standard error, which says what else stopped it. what ends it as it is asked
        # to, as `--markers` does, says nothing
        message = (
            self.usage()
            or "\n\n".join(f"{error}\n{report}" for error, report in self._internal)
            or written.strip()
        )
        if message:
            return {"unavailable": f"pytest stopped before it collected anything: {message}"}
        ended = f", ending with exit code {int(code)}" if code is not None else ""
        return {"unavailable": f"pytest collected nothing{ended}"}

    def pytest_exception_interact(self, node, call, report):
        if not isinstance(report, pytest.CollectReport) or call.excinfo is None:
            return
        error = call.excinfo.value
        path = getattr(node, "path", None)
        cause = getattr(error, "cause", None)
        # a `conftest` that failed to import is an error of the `conftest`'s
        if type(error).__name__ == "ConftestImportFailure" and isinstance(cause, BaseException):
            path = getattr(error, "path", path)
            error = cause
        elif isinstance(error, pytest.Collector.CollectError) and isinstance(
            error.__cause__, BaseException
        ):
            error = error.__cause__
        if path is None:
            return
        self._failed_at[report.nodeid] = (
            os.fspath(path),
            _raised_at(error, path),
            _made_at(_applied_mark(error), path),
        )

    @pytest.hookimpl(wrapper=True, trylast=True)
    def pytest_make_collect_report(self, collector):
        # the summary of a collector's failure is read from the report pytest's own implementation
        # of the hook makes, in this wrapper, the innermost, before another plugin's wrapper may
        # change it, with the exception it was made of, which pytest keeps on it as `call`
        report = yield
        excinfo = getattr(getattr(report, "call", None), "excinfo", None)
        if report.failed and excinfo is not None:
            self._summaries[report.nodeid] = (
                report.longrepr,
                _collect_summary(collector, excinfo.value, report.longrepr),
            )
        return report

    def pytest_collectreport(self, report):
        if not report.failed:
            return
        failed_at = self._failed_at.pop(report.nodeid, None)
        made = self._summaries.pop(report.nodeid, None)
        if failed_at is None:
            fspath = report.fspath
            path = os.path.join(self._rootpath, fspath) if fspath else None
            line = None
            mark = None
        else:
            path, line, mark = failed_at
        name = report.nodeid.rsplit("::", 1)[-1].rstrip("/").rsplit("/", 1)[-1] or None
        # what a plugin made the report instead is summarised as pytest's short test summary
        # reads it
        if made is not None and made[0] is report.longrepr:
            summary = made[1]
        else:
            summary = _summary(_crash(report.longrepr))
        self.errors.append(
            {
                "path": path,
                "name": name,
                "message": str(report.longrepr),
                "summary": summary,
                "line": line,
                "mark": mark,
            }
        )

    def pytest_internalerror(self, excrepr, excinfo):
        self._internal.append((excinfo.exconly(), str(excrepr)))
        self.errors.append(
            {
                "path": None,
                "name": None,
                "message": str(excrepr),
                "summary": _exception_line(excinfo.value),
                "line": None,
            }
        )

    def pytest_collectstart(self, collector):
        # the session's own collecting is of the arguments, which may name nothing that is there
        if not isinstance(collector, pytest.Session):
            self.collecting = True

    @pytest.hookimpl(trylast=True)
    def pytest_collection_finish(self, session):
        self.items = [row for row in map(_row, session.items) if row is not None]

    @pytest.hookimpl(wrapper=True, tryfirst=True)
    def pytest_collection(self):
        try:
            result = yield
        except pytest.UsageError as error:
            # before it collects, as when what it is asked to collect is not there, it collected
            # nothing. after, as a `-k` it cannot read or `--strict-config` stops it, the error is
            # the answer's, beside what was collected
            self.usage_error = error
            if self.collecting:
                usage = self.usage()
                self.errors.append(
                    {
                        "path": None,
                        "name": None,
                        "message": usage,
                        "summary": _summary(usage),
                        "line": None,
                    }
                )
            self.end()
        self.end()
        return result

    @pytest.hookimpl(wrapper=True, tryfirst=True)
    def pytest_sessionfinish(self):
        # reached only when collecting stopped before it was done, as an internal error stops it,
        # or pytest collected for something else than the hook, as `--fixtures` does
        self.end()
        return (yield)

    def end(self):
        # the session is never finished: what pytest and its plugins do as a session ends, write
        # a report or remove the snapshots no test used, is not for a run that ran no test. what
        # pytest's own terminal reporter writes then is written all the same, as it is pytest's
        # report of what it collected
        answer = self.answer(None)
        _summarize(self._config)
        sys.stdout.flush()
        sys.stderr.flush()
        _write(_OUT, answer)
        os._exit(0)

    def answer(self, code):
        if self.collecting:
            return {"items": self.items, "errors": self.errors}
        return self.stopped("".join(self.stderr.written), code)


def _summarize(config):
    # what pytest's terminal reporter writes as a session finishes that is its own and not a
    # plugin's: the errors, the warnings and the short summary, which `--no-summary` leaves out,
    # and then the count of what was collected. a reporter a plugin put in its place is the
    # plugin's, which writes what it writes as the session finishes, which it never does here
    from _pytest.terminal import TerminalReporter

    reporter = None if config is None else config.pluginmanager.get_plugin("terminalreporter")
    if not isinstance(reporter, TerminalReporter):
        return
    try:
        reporter.write_line("")
        if not reporter.no_summary:
            # its implementation of `pytest_terminal_summary`, a wrapper around the plugins'
            summary = reporter.pytest_terminal_summary()
            try:
                next(summary)
                next(summary)
            except StopIteration:
                pass
        reporter.summary_stats()
    except Exception:
        # the report is pytest's, and what was collected is written whatever becomes of it
        pass


def _crash(longrepr):
    # the message of the crash pytest's report of a failure has, as its short test summary reads it.
    # a report given as a plain string, as a plugin's `repr_failure` may give it, has none, and nor
    # has a collector's `CollectError`, which pytest reports as the text it was raised with
    message = getattr(getattr(longrepr, "reprcrash", None), "message", None)
    return message if isinstance(message, str) else None


def _collect_summary(collector, error, longrepr):
    # the summary of `longrepr`, the report pytest made of `collector` failing on `error`. pytest's
    # own `repr_failure` of a collector reports a `CollectError` as the text it was raised with,
    # and another error as its traceback, that of its cause for a `conftest` that failed to import:
    # what that text or traceback is of is known, and summarised as python writes it where pytest's
    # short test summary has no line of it. of a collector that reports its failures itself, the
    # summary is what pytest's short test summary reads
    if type(collector).repr_failure is not pytest.Collector.repr_failure:
        return _summary(_crash(longrepr))
    imported = _importtestmodule_error(error)
    if imported is not None:
        return _imported_summary(imported)
    if isinstance(error, _ConftestImportFailure):
        error = _conftest_cause(error)
    if isinstance(error, SyntaxError) and _crash(longrepr) is not None:
        # whose crash line pytest writes as python does, after where in the source it is
        return _exception_line(error)
    return _summary(_crash(longrepr))


def _conftest_cause(failure):
    # the error a `conftest` failed to import on, which pytest reports in place of `failure`: its
    # `cause` from pytest 8.1, and the exception of its `excinfo` before
    cause = getattr(failure, "cause", None)
    if cause is None:
        excinfo = getattr(failure, "excinfo", None)
        if isinstance(excinfo, tuple) and len(excinfo) == 3:
            cause = excinfo[1]
    return cause


def _importtestmodule_error(error):
    # the error pytest's `importtestmodule` raised `error`, a `CollectError`, from, where it did:
    # the text of the `CollectError` is what pytest writes of that error, as `--fulltrace` has its
    # traceback in place of the text
    if not isinstance(error, pytest.Collector.CollectError):
        return None
    importtestmodule = getattr(getattr(_pytest_python, "importtestmodule", None), "__code__", None)
    raised = error.__traceback__
    while raised is not None and raised.tb_next is not None:
        raised = raised.tb_next
    if importtestmodule is None or raised is None or raised.tb_frame.f_code is not importtestmodule:
        return None
    return error.__cause__


def _imported_summary(error):
    # what `importtestmodule` writes of `error`, as it tells them apart, in order: a `SyntaxError`
    # and an `ImportError` with python's traceback of them, which ends with the line python writes
    # the error as, and a mismatch of the module imported with the file, and a skip outside a test,
    # with text of pytest's own
    if isinstance(error, SyntaxError):
        return _exception_line(error)
    if isinstance(error, _ImportPathMismatchError):
        return None
    if isinstance(error, ImportError):
        return _exception_line(error)
    return None


def _exception_line(error):
    # the line python writes `error` as, `ModuleNotFoundError: No module named 'x'`, last of what
    # `traceback` writes of it but for its notes, cut at its first line break: the name of the
    # error's type and `str` of it, or for a `SyntaxError`, its `msg`. it is made here as
    # `traceback` makes it, as a `traceback.TracebackException` of the error would also work out
    # the suggestion python adds to an `ImportError` of a name from a module, which it does by
    # importing the module, running the project's code once more: the suggestion is left out. a
    # line with nothing after the name, as of an error whose `str` starts with a line break, is
    # none
    kind = type(error)
    name = kind.__qualname__
    module = kind.__module__
    if module not in ("__main__", "builtins"):
        name = f"{module if isinstance(module, str) else '<unknown>'}.{name}"
    if isinstance(error, SyntaxError):
        suffix = ""
        if error.lineno is None and error.filename is not None:
            suffix = f" ({error.filename})"
        line = f"{name}: {error.msg or '<no detail available>'}{suffix}"
    else:
        # `traceback`'s own, which takes the name and the error from python 3.10 to 3.14, and
        # writes what it writes when `str` of the error fails as each of them does
        final_line = getattr(traceback, "_format_final_exc_line", None)
        if final_line is None:
            return None
        try:
            line = final_line(name, error)
        except TypeError:
            return None
    line = line.split("\n", 1)[0]
    if line != name and not line[len(name) + 1 :].strip():
        return None
    return line


def _summary(message):
    # the first line of an error's message, the line of it pytest's short test summary shows, where
    # it has anything on it
    if message is None:
        return None
    line = message.split("\n", 1)[0]
    return line if line.strip() else None


def _line(node, path):
    # the 0-based line `node` is at, when it is a line of `path`
    try:
        location, line, _ = node.reportinfo()
    except Exception:
        return None
    if line is None or line < 0 or not _same(location, path):
        return None
    return line


def _row(item):
    # `None` for an item whose node id is not its file's and what comes after
    file = item.getparent(pytest.File)
    if file is None:
        return None
    path = os.fspath(item.path)
    prefix = file.nodeid + "::"
    if not item.nodeid.startswith(prefix):
        return None

    parents = []
    node = item.parent
    outside = (pytest.Session, pytest.Directory)
    while node is not None and node is not file and not isinstance(node, outside):
        if not node.nodeid.startswith(prefix):
            return None
        parents.append(
            {"id": node.nodeid[len(prefix):], "name": node.name, "line": _line(node, path)}
        )
        node = node.parent
    parents.reverse()
    row = {
        "path": path,
        "id": item.nodeid[len(prefix):],
        "name": item.name,
        "parents": parents,
        "line": _line(item, path),
        "unittest": type(item).__name__ == "TestCaseFunction",
    }
    original = getattr(item, "originalname", None)
    callspec = getattr(item, "callspec", None)
    if callspec is not None and original:
        row["function"] = original
        row["functionId"] = (parents[-1]["id"] + "::" if parents else "") + original
        parameter_set = _parameter_set(callspec, path)
        if parameter_set is not None:
            row["parameterSet"] = parameter_set
    return row


# each `parametrize` mark a call made, by the mark: where the call is, how many arguments it was
# given by position and the names of those it was given by name, and where it wrote the parameter
# sets out as a list or a tuple, the argument that gave them, and those sets, with what they held
# as the mark was made. python says where the expression it runs is from 3.11, as lines and the
# columns of their utf-8 text
_written = {}
_mark_call = pytest.MarkDecorator.__call__


def _recording_mark_call(self, *args, **kwargs):
    __tracebackhide__ = True
    made = _mark_call(self, *args, **kwargs)
    # a mark given arguments before, as `pytest.mark.parametrize("x")([1])`, has arguments this
    # call did not write
    if (
        isinstance(made, pytest.MarkDecorator)
        and made.name == "parametrize"
        and not self.mark.args
        and not self.mark.kwargs
    ):
        if "argvalues" in kwargs:
            argument, sets = "argvalues", kwargs["argvalues"]
        elif len(args) > 1:
            argument, sets = 1, args[1]
        else:
            argument, sets = None, None
        if type(sets) not in (list, tuple):
            argument, sets = None, None
        site = _call_site(sys._getframe(1))
        if site is not None:
            given = (len(args), sorted(kwargs))
            held = None if sets is None else tuple(sets)
            _written[id(made.mark)] = (made.mark, site, given, argument, sets, held)
    return made


pytest.MarkDecorator.__call__ = _recording_mark_call


# where each instruction of a code object is, as `co_positions` lists them, with the code object,
# by its id: a code object's own hash reads all it holds
_positions = {}


def _call_site(frame):
    # the file and the lines and columns of the call the code of `frame` is making
    code = frame.f_code
    kept = _positions.get(id(code))
    if kept is None or kept[0] is not code:
        listing = getattr(code, "co_positions", None)
        if listing is None:
            return None
        kept = _positions[id(code)] = (code, list(listing()))
    positions = kept[1]
    instruction = frame.f_lasti // 2
    if instruction >= len(positions) or None in positions[instruction]:
        return None
    line, end_line, column, end_column = positions[instruction]
    return code.co_filename, [line, column, end_line, end_column]


# the parametrizations made of each test function, by its `Metafunc`, and those each set of a
# test's arguments came from, by the set
_parametrizations = weakref.WeakKeyDictionary()
_came_from = {}
_parametrize = pytest.Metafunc.parametrize


def _recording_parametrize(self, *args, **kwargs):
    __tracebackhide__ = True
    replaced = list(self._calls)
    result = _parametrize(self, *args, **kwargs)
    made = _parametrizations.setdefault(self, [])
    made.append(_written_sets(kwargs.get("_param_mark"), args, kwargs))
    for callspec in replaced:
        _came_from.pop(id(callspec), None)
    for callspec in self._calls:
        # the set is kept, so that its id is no other object's
        _came_from[id(callspec)] = (callspec, made)
    return result


pytest.Metafunc.parametrize = _recording_parametrize


def _written_sets(mark, args, kwargs):
    # where a call wrote the parameter sets of a parametrization: pytest's own of `mark`, as its
    # `pytest_generate_tests` makes it, given the very sets the call that made the mark wrote out,
    # holding what they held then, so that the n-th set is the n-th the call wrote
    written = _written.get(id(mark)) if mark is not None else None
    if written is None or written[0] is not mark or written[3] is None:
        return None
    _, (path, call), (positional, keywords), argument, sets, held = written
    given = kwargs.get("argvalues", args[1] if len(args) > 1 else None)
    if given is not sets or len(sets) != len(held):
        return None
    if any(now is not then for now, then in zip(sets, held)):
        return None
    return {
        "path": path,
        "call": call,
        "positional": positional,
        "keywords": keywords,
        "argument": argument,
    }


def _made_at(mark, path):
    # the call that made the `parametrize` mark `mark`, where it is in `path`
    written = _written.get(id(mark)) if mark is not None else None
    if written is None or written[0] is not mark:
        return None
    _, (site, call), (positional, keywords), _, _, _ = written
    if not _same(site, path):
        return None
    return {"call": call, "positional": positional, "keywords": keywords}


def _applying():
    # the code of each function that applies a `parametrize` mark as pytest collects, by its id,
    # with how the mark it is applying is read from the locals of a call of it:
    # `Metafunc.parametrize`, as pytest's `pytest_generate_tests` calls it with each mark of a test
    # and the one that records what it makes takes it, and, before, pytest's reading of the names
    # a test's marks parametrize, which pytest 9 also checks the `indirect` of. a code object's
    # own equality reads what it holds, which another function's can hold too
    reads = [(_recording_parametrize.__code__, lambda local: local["kwargs"].get("_param_mark"))]
    direct = getattr(_pytest_fixtures, "_get_direct_parametrize_args", None)
    if direct is not None:
        reads.append((direct.__code__, lambda local: local.get("marker")))
    generate = getattr(_pytest_fixtures.FixtureManager, "pytest_generate_tests", None)
    for code in getattr(getattr(generate, "__code__", None), "co_consts", ()):
        if getattr(code, "co_name", None) == "get_parametrize_mark_argnames":
            reads.append((code, lambda local: local.get("mark")))
    return {id(code): (code, read) for code, read in reads}


_APPLYING = _applying()
# the directory of pytest's own code
_PYTEST_DIR = os.path.dirname(os.path.realpath(_pytest_python.__file__))


def _applied_mark(error):
    # the `parametrize` mark pytest was applying as it raised `error` itself: that of the innermost
    # of the frames `error` was raised through that applies one, where every frame from there in
    # is pytest's own, or by's, so that no code of the project's raised it, as a generator of the
    # parameter sets does that raises as pytest reads it
    frames = []
    raised = error.__traceback__
    while raised is not None:
        frames.append(raised.tb_frame)
        raised = raised.tb_next
    for frame in reversed(frames):
        applying = _APPLYING.get(id(frame.f_code))
        if applying is not None and applying[0] is frame.f_code:
            mark = applying[1](frame.f_locals)
            return mark if isinstance(mark, pytest.Mark) else None
        filename = os.path.realpath(frame.f_code.co_filename)
        in_pytest = filename.startswith(_PYTEST_DIR + os.sep)
        if not in_pytest and filename not in _by_runner._MACHINERY:
            return None
    return None


def _parameter_set(callspec, path):
    # the parameter set `callspec` came from, where it came from one alone written in `path`: of
    # the one parametrization made of its test, pytest's own of a mark the code made there
    came_from = _came_from.get(id(callspec))
    if came_from is None or came_from[0] is not callspec or len(came_from[1]) != 1:
        return None
    written = came_from[1][0]
    if written is None or not _same(written["path"], path):
        return None
    indices = set(callspec.indices.values())
    if len(indices) != 1:
        return None
    return {
        "index": indices.pop(),
        "call": written["call"],
        "positional": written["positional"],
        "keywords": written["keywords"],
        "argument": written["argument"],
    }


def main():
    collection = _Collection()
    stderr = _Stderr(sys.stderr)
    collection.stderr = stderr
    sys.stderr = stderr
    try:
        code = pytest.main(sys.argv[2:], plugins=[collection])
    except (Exception, SystemExit) as error:
        # what pytest itself does not catch, as an error in a plugin's `pytest_addoption` or a
        # `conftest` that exits as it is imported
        code = None
        stderr.written.append("".join(traceback.format_exception_only(type(error), error)))
    finally:
        sys.stderr = stderr.stream
    if collection.collecting:
        _write(_OUT, {"items": collection.items, "errors": collection.errors})
    else:
        _write(_OUT, collection.stopped("".join(stderr.written), code))


main()
"#;
