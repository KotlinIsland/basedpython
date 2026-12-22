//! The python processes that run the bodies of type functions.

use std::cell::Cell;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ruff_python_ast::PythonVersion;
use serde_json::Value;

const WORKER: &str = include_str!("worker.py");

/// How long python may take over one application, with the applications its body makes. Time the
/// checker spends answering questions is not counted.
///
/// The checker waits while a body runs, so a `while True` must not hang it.
const TIMEOUT: Duration = Duration::from_secs(10);

/// How long a worker is given to end what it runs before it is killed.
const STOPPING: Duration = Duration::from_secs(2);

/// How much of a worker's stderr is kept to explain why it exited.
const KEPT_STDERR: usize = 2048;

/// The workers no application is using.
///
/// A thread takes one for as long as an application runs and never waits for another thread's, so
/// there are at most as many as there are checking threads. A cap that made a thread wait would
/// deadlock: the threads holding every worker may be waiting for a query that the thread without
/// one has started.
static IDLE: Mutex<Vec<Worker>> = Mutex::new(Vec::new());

static RUNS: AtomicU64 = AtomicU64::new(0);

/// How many times this process has run the body of a type function.
///
/// What a body returns depends on what python found when it ran, which no file says. A result kept
/// beyond the process that made it is kept only where no type function ran while it was made.
pub fn type_function_runs() -> u64 {
    RUNS.load(Ordering::SeqCst)
}

pub(super) fn count_run() {
    RUNS.fetch_add(1, Ordering::SeqCst);
}

/// A python process running `worker.py`.
pub(super) struct Worker {
    interpreter: String,
    child: Child,
    /// Closing this ends the process and the application it runs.
    requests: Option<ChildStdin>,
    /// Whether the process can run another application once it has run one.
    runs_again: bool,
    replies: Receiver<String>,
    stderr: Arc<Mutex<Vec<u8>>>,
    version: PythonVersion,
    remaining: Cell<Duration>,
}

impl Worker {
    /// Takes an idle worker of `interpreter`, or starts one.
    pub(super) fn acquire(interpreter: &str) -> Result<Self, String> {
        let idle = {
            let mut idle = IDLE.lock().unwrap_or_else(PoisonError::into_inner);
            idle.iter()
                .position(|worker| worker.interpreter == interpreter)
                .map(|index| idle.swap_remove(index))
        };
        if let Some(mut worker) = idle
            && matches!(worker.child.try_wait(), Ok(None))
        {
            worker.remaining.set(TIMEOUT);
            // what an earlier application printed says nothing about this one
            worker
                .stderr
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
            return Ok(worker);
        }
        Self::start(interpreter)
    }

    /// Makes the worker available again. Only a worker that has answered everything it was asked
    /// may be released; any other is dropped, which stops it.
    pub(super) fn release(self) {
        if !self.runs_again {
            return;
        }
        IDLE.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(self);
    }

    fn start(interpreter: &str) -> Result<Self, String> {
        let failed = |error: std::io::Error| {
            format!("could not start `{interpreter}` to run a type function: {error}")
        };
        let mut child = Command::new(interpreter)
            .arg("-c")
            .arg(WORKER)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(failed)?;
        let (Some(requests), Some(stdout), Some(mut errors)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(format!("could not talk to `{interpreter}`"));
        };

        // a pipe has no read with a timeout, so a thread reads and the checker waits on a channel.
        // both threads end when the process does
        let (sender, replies) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        // an unread stderr fills its pipe, which blocks a body that prints a lot
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&stderr);
        std::thread::spawn(move || {
            let mut chunk = [0; 1024];
            while let Ok(read @ 1..) = errors.read(&mut chunk) {
                let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
                kept.extend_from_slice(&chunk[..read]);
                let excess = kept.len().saturating_sub(KEPT_STDERR);
                kept.drain(..excess);
            }
        });

        let mut worker = Self {
            interpreter: interpreter.to_string(),
            child,
            requests: Some(requests),
            runs_again: false,
            replies,
            stderr,
            version: PythonVersion::default(),
            remaining: Cell::new(TIMEOUT),
        };
        let ready = worker.receive()?;
        let part = |index: usize| {
            ready["version"][index]
                .as_u64()
                .and_then(|part| u8::try_from(part).ok())
        };
        let (Some(major), Some(minor)) = (part(0), part(1)) else {
            return Err(format!("`{interpreter}` did not say which python it is"));
        };
        worker.version = PythonVersion { major, minor };
        worker.runs_again = ready["again"] == true;
        // starting python is not part of the application's time
        worker.remaining.set(TIMEOUT);
        Ok(worker)
    }

    pub(super) fn version(&self) -> PythonVersion {
        self.version
    }

    pub(super) fn send(&mut self, message: &Value) -> Result<(), String> {
        let mut line = message.to_string();
        line.push('\n');
        let sent = self.requests.as_mut().is_some_and(|requests| {
            requests
                .write_all(line.as_bytes())
                .and_then(|()| requests.flush())
                .is_ok()
        });
        if sent { Ok(()) } else { Err(self.exited()) }
    }

    pub(super) fn receive(&mut self) -> Result<Value, String> {
        let started = Instant::now();
        let line = self.replies.recv_timeout(self.remaining.get());
        self.remaining
            .set(self.remaining.get().saturating_sub(started.elapsed()));
        match line {
            Ok(line) => match serde_json::from_str::<Value>(&line) {
                Ok(message) if message["op"] == "exited" => Err(self.exited()),
                Ok(message) => Ok(message),
                Err(error) => Err(format!("its answer could not be read: {error}")),
            },
            Err(RecvTimeoutError::Timeout) => {
                self.stop();
                Err(format!(
                    "it did not finish within {}s and was killed",
                    TIMEOUT.as_secs()
                ))
            }
            Err(RecvTimeoutError::Disconnected) => Err(self.exited()),
        }
    }

    /// Ends the process, and the one it started for the application if there is one.
    ///
    /// The process ends that one when it sees that it will be sent nothing more, so it is only
    /// killed itself if it does not end.
    fn stop(&mut self) {
        self.requests = None;
        if self.runs_again {
            let asked = Instant::now();
            while matches!(self.child.try_wait(), Ok(None)) && asked.elapsed() < STOPPING {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn exited(&mut self) -> String {
        self.stop();
        let stderr = self.stderr.lock().unwrap_or_else(PoisonError::into_inner);
        let stderr = String::from_utf8_lossy(&stderr);
        format!("python exited while running it\n{stderr}")
            .trim_end()
            .to_string()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}
