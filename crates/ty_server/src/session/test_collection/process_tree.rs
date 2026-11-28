//! the processes a collection runs, ended together: `by collect-tests`, the interpreter it starts
//! and whatever a `conftest` starts in turn
//!
//! on unix they are a process group of their own, which `by collect-tests` leads. on windows they
//! are a job, which also ends them should the server end without ending them itself

use std::io;
use std::process::{Child, Command, ExitStatus};
use std::sync::{Mutex, MutexGuard, PoisonError};

pub(crate) struct ProcessTree {
    /// `None` once the tree was ended, after which nothing of it is ever signalled again
    tree: Mutex<Option<platform::Tree>>,
}

impl std::fmt::Debug for ProcessTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessTree").finish_non_exhaustive()
    }
}

impl ProcessTree {
    /// starts `command` as the first process of a tree of its own
    pub(crate) fn spawn(command: &mut Command) -> io::Result<(Child, ProcessTree)> {
        let (child, tree) = platform::spawn(command)?;
        Ok((
            child,
            ProcessTree {
                tree: Mutex::new(Some(tree)),
            },
        ))
    }

    fn tree(&self) -> MutexGuard<'_, Option<platform::Tree>> {
        self.tree.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// ends every process of the tree, unless it has ended already
    pub(crate) fn kill(&self) {
        if let Some(tree) = self.tree().as_ref() {
            tree.kill();
        }
    }

    /// waits for `child`, the first process of the tree, to end, and then ends the rest of it
    pub(crate) fn wait(&self, child: &mut Child) -> io::Result<ExitStatus> {
        platform::wait_for_exit(child)?;
        if let Some(tree) = self.tree().take() {
            tree.kill();
        }
        child.wait()
    }
}

#[cfg(unix)]
mod platform {
    use std::io;
    use std::os::unix::process::CommandExt as _;
    use std::process::{Child, Command};

    pub(super) struct Tree {
        group: libc::pid_t,
    }

    pub(super) fn spawn(command: &mut Command) -> io::Result<(Child, Tree)> {
        let child = command.process_group(0).spawn()?;
        let group = libc::pid_t::try_from(child.id()).map_err(io::Error::other)?;
        Ok((child, Tree { group }))
    }

    impl Tree {
        pub(super) fn kill(&self) {
            // SAFETY: `killpg` touches no memory of this process. the group's leader is not
            // reaped before the tree is marked ended, so the group id is still the tree's
            #[expect(unsafe_code)]
            unsafe {
                libc::killpg(self.group, libc::SIGKILL);
            }
        }
    }

    /// waits for `child` to end without reaping it, so that its pid, the group's id, is not
    /// given to another process while the group is still signalled by it
    pub(super) fn wait_for_exit(child: &Child) -> io::Result<()> {
        let pid = libc::id_t::from(child.id());
        loop {
            // SAFETY: `info` is a `siginfo_t` of our own that `waitid` writes into
            #[expect(unsafe_code)]
            let waited = unsafe {
                let mut info: libc::siginfo_t = std::mem::zeroed();
                libc::waitid(
                    libc::P_PID,
                    pid,
                    &raw mut info,
                    libc::WEXITED | libc::WNOWAIT,
                )
            };
            if waited == 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::io;
    use std::os::windows::io::AsRawHandle as _;
    use std::process::{Child, Command};

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };

    pub(super) struct Tree {
        job: HANDLE,
    }

    // SAFETY: a job's handle may be used from any thread
    #[expect(unsafe_code)]
    unsafe impl Send for Tree {}

    pub(super) fn spawn(command: &mut Command) -> io::Result<(Child, Tree)> {
        // SAFETY: a job of our own, with no name and the default security, closed by `Tree`'s
        // drop; the limits are a `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` of the size given
        #[expect(unsafe_code)]
        let tree = unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            let tree = Tree { job };
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                    .map_err(io::Error::other)?,
            );
            if set == 0 {
                return Err(io::Error::last_os_error());
            }
            tree
        };
        let mut child = command.spawn()?;
        // SAFETY: both handles are open: the job's is `tree`'s, the process's is `child`'s
        #[expect(unsafe_code)]
        let assigned = unsafe { AssignProcessToJobObject(tree.job, child.as_raw_handle()) };
        if assigned == 0 {
            let error = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok((child, tree))
    }

    impl Tree {
        pub(super) fn kill(&self) {
            // SAFETY: the job's handle is open until `Tree` is dropped
            #[expect(unsafe_code)]
            unsafe {
                TerminateJobObject(self.job, 1);
            }
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            // SAFETY: the job's handle is `Tree`'s own, and closed once
            #[expect(unsafe_code)]
            unsafe {
                CloseHandle(self.job);
            }
        }
    }

    /// a process's handle stays open while `Child` holds it, so waiting for it ends nothing
    pub(super) fn wait_for_exit(child: &mut Child) -> io::Result<()> {
        child.wait().map(drop)
    }
}
