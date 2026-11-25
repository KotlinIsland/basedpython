use std::num::NonZeroUsize;

use crate::session::Session;
use crossbeam::channel::TrySendError;

mod task;
mod thread;

use ruff_db::STACK_SIZE;

use self::{
    task::{BackgroundTaskBuilder, SyncTask},
    thread::ThreadPriority,
};
use crate::session::client::Client;
pub(super) use task::{BackgroundSchedule, Task};

/// The event loop thread is actually a secondary thread that we spawn from the
/// _actual_ main thread. This secondary thread has a larger stack size
/// than some OS defaults (Windows, for example) and is also designated as
/// high-priority.
pub(crate) fn spawn_main_loop(
    func: impl FnOnce() -> crate::Result<()> + Send + 'static,
) -> crate::Result<thread::JoinHandle<crate::Result<()>>> {
    const MAIN_THREAD_NAME: &str = "ty:main";
    Ok(
        thread::Builder::new(thread::ThreadPriority::LatencySensitive)
            .name(MAIN_THREAD_NAME.into())
            .stack_size(STACK_SIZE)
            .spawn(func)?,
    )
}

pub(crate) struct Scheduler {
    fmt_pool: thread::Pool,
    background_pool: thread::Pool,
    search_lane: thread::Pool,
}

impl Scheduler {
    pub(super) fn new(worker_threads: NonZeroUsize) -> Self {
        const FMT_THREADS: usize = 1;
        const SEARCH_THREADS: usize = 1;
        Self {
            fmt_pool: thread::Pool::new(NonZeroUsize::try_from(FMT_THREADS).unwrap()),
            background_pool: thread::Pool::new(worker_threads),
            search_lane: thread::Pool::unbounded(
                NonZeroUsize::try_from(SEARCH_THREADS).unwrap(),
                "ty:search",
            ),
        }
    }

    /// a scheduler whose worker queue holds `capacity` jobs, so that a test can fill it
    #[cfg(test)]
    pub(super) fn with_worker_queue(worker_threads: NonZeroUsize, capacity: usize) -> Self {
        Self {
            fmt_pool: thread::Pool::new(NonZeroUsize::MIN),
            background_pool: thread::Pool::bounded(worker_threads, capacity),
            search_lane: thread::Pool::unbounded(NonZeroUsize::MIN, "ty:search"),
        }
    }

    /// Dispatches a `task` by either running it as a blocking function or
    /// executing it on a background thread pool.
    pub(super) fn dispatch(
        &mut self,
        task: task::Task,
        session: &mut Session,
        client: &Client,
    ) -> Result<(), TrySendError<()>> {
        match task {
            Task::Sync(SyncTask { func }) => {
                func(session, client);
            }
            Task::Background(BackgroundTaskBuilder {
                schedule,
                builder: func,
                ..
            }) => {
                let job = match schedule {
                    BackgroundSchedule::Worker => {
                        self.background_pool.spawn(ThreadPriority::Worker)
                    }
                    BackgroundSchedule::LatencySensitive => {
                        self.background_pool.spawn(ThreadPriority::LatencySensitive)
                    }
                    BackgroundSchedule::Fmt => {
                        self.fmt_pool.spawn(ThreadPriority::LatencySensitive)
                    }
                    BackgroundSchedule::Search => self.search_lane.spawn(ThreadPriority::Worker),
                }?;
                let task = func(session);
                let client = client.clone();
                job.run(move || task(&client))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::time::Duration;

    use super::thread::{Pool, ThreadPriority};
    use crate::server::{Action, Event, main_loop_channel};

    /// The main loop hands work to the pool, and it takes what comes back off its own queue. A
    /// worker that cannot put its result down stops there, holding whatever it was handed: the
    /// snapshot of the database its job was built with included. An edit the main loop applies
    /// waits for every snapshot to be let go, so the main loop, waiting on the worker, never
    /// reaches the take that would have let the worker go. Nothing in the server moves after that.
    ///
    /// So every job the pool was handed has to be able to finish, putting its result down,
    /// before the main loop reads any of them back. Handing out far more work than the main loop
    /// reads at once is what a burst of editor requests does — with a `by check` asking for the
    /// project's diagnostics in among them.
    #[test]
    fn a_worker_that_has_finished_never_waits_on_the_main_loop() {
        const JOBS: usize = 512;
        const WORKERS: NonZeroUsize = NonZeroUsize::new(2).unwrap();
        const PATIENCE: Duration = Duration::from_secs(30);

        let (sender, receiver) = main_loop_channel();
        let (finished, all_finished) = crossbeam::channel::unbounded();

        let mut pool = Pool::new(WORKERS);
        for _ in 0..JOBS {
            let sender = sender.clone();
            let finished = finished.clone();
            pool.spawn(ThreadPriority::Worker)
                .expect("the pool's queue to have room for every job")
                .run(move || {
                    // ignored rather than unwrapped: a regression leaves this test's own
                    // receiver dropped, and a panic in a pool job aborts the process, which
                    // would take the failure message with it
                    sender.send(Event::Action(Action::RescanProjects)).ok();
                    finished.send(()).ok();
                })
                .expect("the pool's threads to be running");
        }

        for _ in 0..JOBS {
            all_finished
                .recv_timeout(PATIENCE)
                .expect("every job to have finished without any event having been read back");
        }

        for _ in 0..JOBS {
            receiver
                .recv_timeout(PATIENCE)
                .expect("every job's event to have reached the queue");
        }
    }

    /// A job on the search lane runs for as long as its search of the workspace takes. Handing
    /// the lane more work meanwhile must not wait for it, or the main loop, which hands the work
    /// out, would stop too: answering nothing else, and unable to take the cancellation that
    /// would end the long job.
    #[test]
    fn handing_a_busy_search_lane_more_work_never_waits() {
        const JOBS: usize = 64;
        const PATIENCE: Duration = Duration::from_secs(30);

        let mut pool = Pool::unbounded(NonZeroUsize::new(1).unwrap(), "test:search");
        let (release, released) = crossbeam::channel::bounded::<()>(0);
        pool.spawn(ThreadPriority::Worker)
            .expect("an unbounded queue to have room")
            .run(move || {
                released.recv().ok();
            })
            .expect("the lane's thread to be running");

        let (dispatched, all_dispatched) = crossbeam::channel::bounded(1);
        let dispatching = std::thread::spawn(move || {
            for _ in 0..JOBS {
                pool.spawn(ThreadPriority::Worker)
                    .expect("an unbounded queue to have room")
                    .run(|| {})
                    .expect("the lane's thread to be running");
            }
            dispatched.send(()).ok();
            pool
        });

        let outcome = all_dispatched.recv_timeout(PATIENCE);
        release.send(()).ok();
        drop(dispatching.join());
        outcome.expect("every job to have been handed to the lane while its one thread was busy");
    }
}
