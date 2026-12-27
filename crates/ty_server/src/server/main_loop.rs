use crate::document::DocumentVersion;
use crate::project_server;
use crate::server::schedule::{BackgroundSchedule, Scheduler, Task};
use crate::server::{MAX_QUEUED_REQUESTS, Server, api};
use crate::session::client::{Client, ClientResponseHandler};
use crate::session::test_collection;
use crate::session::{ClientOptions, Session, SuspendedWorkspaceDiagnosticRequest};
use anyhow::anyhow;
use crossbeam::channel::TrySendError;
use lsp_server::{ErrorCode, Message, Request, RequestId, ResponseError};
use lsp_types::Notification;
use lsp_types::Uri;
use ruff_db::system::SystemPathBuf;
use std::panic::AssertUnwindSafe;
use ty_project::watch::ChangeEvent;

/// How many fresh snapshots a command-line request gets before it is told to check for
/// itself.
///
/// Every retry is a check that ran and was cancelled, so this is bounded by patience rather
/// than by correctness: a session being typed into cancels checks faster than they finish,
/// and the caller has a cold path that always works.
const RETRY_LIMIT: u8 = 3;

pub(crate) type ConnectionSender = crossbeam::channel::Sender<Message>;
pub(crate) type MainLoopSender = crossbeam::channel::Sender<Event>;
pub(crate) type MainLoopReceiver = crossbeam::channel::Receiver<Event>;

/// The queue every event reaches the main loop through.
///
/// Unbounded, and it has to be. The main loop is the only thing that takes events out of it,
/// and it is also — through everything it hands a [`Client`] to — one of the things that puts
/// them in: a worker answers a request by queueing the response here, a command-line request
/// arrives here, and a task the main loop runs on its own thread queues from here too.
///
/// A bounded queue turns that into a cycle. Workers fill it and block, each still holding the
/// snapshot of the database its job was built with; the main loop is by then applying an edit,
/// which waits for every snapshot to be let go; and the one thread that would have drained the
/// events is the thread that is waiting. Nothing after that makes progress — not the editor's
/// requests, not a `by check` asking for the project's diagnostics, not the shutdown that would
/// have ended it.
///
/// What a bound would have bought is backpressure on work that is already done: an event is a
/// response to hand back or a note to act on, never a unit of work to schedule. Holding one
/// back does not make less of it. What limits how many can be in flight is the number of
/// requests the editor has outstanding, which is what the worker pool's own bounded queue is
/// there to pace.
pub(crate) fn main_loop_channel() -> (MainLoopSender, MainLoopReceiver) {
    crossbeam::channel::unbounded()
}

impl Server {
    pub(super) fn main_loop(&mut self) -> crate::Result<()> {
        self.initialize(&Client::new(
            self.main_loop_sender.clone(),
            self.connection.sender.clone(),
        ));

        let mut scheduler = Scheduler::new(self.worker_threads);

        while let Ok(next_event) = self.next_event() {
            let Some(next_event) = next_event else {
                anyhow::bail!("client exited without proper shutdown sequence");
            };

            let client = Client::new(
                self.main_loop_sender.clone(),
                self.connection.sender.clone(),
            );

            match next_event {
                Event::Message(msg) => {
                    let Some(msg) = self.session.should_defer_message(msg) else {
                        continue;
                    };

                    match msg {
                        Message::Request(req) => {
                            self.session
                                .request_queue_mut()
                                .incoming_mut()
                                .register(req.id.clone(), req.method.clone());

                            if self.session.is_shutdown_requested() {
                                tracing::warn!(
                                    "Received request `{}` after server shutdown was requested, discarding",
                                    &req.method
                                );
                                client.respond_err(
                                    req.id,
                                    ResponseError {
                                        code: ErrorCode::InvalidRequest as i32,
                                        message: "Shutdown already requested".to_owned(),
                                        data: None,
                                    },
                                );
                                continue;
                            }

                            dispatch_request(
                                &mut scheduler,
                                req,
                                &mut self.session,
                                &client,
                                RequestAttempt::Initial,
                            )?;
                        }
                        Message::Notification(notification) => {
                            if notification.method == lsp_types::ExitNotification::METHOD.as_str() {
                                if !self.session.is_shutdown_requested() {
                                    return Err(anyhow!(
                                        "Received exit notification before a shutdown request"
                                    ));
                                }

                                tracing::debug!("Received exit notification, exiting");
                                return Ok(());
                            }

                            scheduler.dispatch(
                                api::notification(notification),
                                &mut self.session,
                                &client,
                            )?;
                        }

                        // Handle the response from the client to a server request
                        Message::Response(response) => {
                            if let Some(handler) = self
                                .session
                                .request_queue_mut()
                                .outgoing_mut()
                                .complete(&response.id)
                            {
                                handler.handle_response(&client, &mut self.session, response);
                            } else {
                                tracing::error!(
                                    "Received a response with ID {}, which was not expected",
                                    response.id
                                );
                            }
                            continue;
                        }
                    }
                }
                Event::Action(action) => match action {
                    Action::SendResponse(response) => {
                        // Filter out responses for already canceled requests.
                        if let Some((start_time, method)) = self
                            .session
                            .request_queue_mut()
                            .incoming_mut()
                            .complete(&response.id)
                        {
                            let duration = start_time.elapsed();
                            tracing::debug!(name: "message response", method, %response.id, duration = format_args!("{:0.2?}", duration));

                            self.connection.sender.send(Message::Response(response))?;
                        } else {
                            tracing::debug!(
                                "Ignoring response for canceled request id={}",
                                response.id
                            );
                        }
                    }

                    Action::RetryRequest(request) => {
                        // Never retry canceled requests.
                        if self
                            .session
                            .request_queue()
                            .incoming()
                            .is_pending(&request.id)
                        {
                            dispatch_request(
                                &mut scheduler,
                                request,
                                &mut self.session,
                                &client,
                                RequestAttempt::Retry,
                            )?;
                        } else {
                            tracing::debug!(
                                "Request {}/{} was cancelled, not retrying",
                                request.method,
                                request.id
                            );
                        }
                    }

                    Action::SendRequest(request) => client.send_request_raw(&self.session, request),

                    Action::PublishDiagnostics { uri, version } => {
                        dispatch_publish(&mut scheduler, &mut self.session, &client, uri, version)?;
                    }

                    // a shutdown cancels the working out, which would ask for it again
                    Action::WarmDjangoStructure if self.session.is_shutdown_requested() => {}

                    Action::WarmDjangoStructure => {
                        match scheduler.dispatch(
                            api::warm_django_structure(),
                            &mut self.session,
                            &client,
                        ) {
                            // the next structure request asks again
                            Ok(()) | Err(TrySendError::Full(())) => {}
                            Err(TrySendError::Disconnected(())) => {
                                anyhow::bail!("Worker pool disconnected")
                            }
                        }
                    }

                    // a shutdown cancels the looking, which would ask for it again
                    Action::CheckEditedTestItems if self.session.is_shutdown_requested() => {}

                    Action::CheckEditedTestItems => {
                        match scheduler.dispatch(
                            api::check_edited_test_items(),
                            &mut self.session,
                            &client,
                        ) {
                            // the next change asks again
                            Ok(()) | Err(TrySendError::Full(())) => {}
                            Err(TrySendError::Disconnected(())) => {
                                anyhow::bail!("Worker pool disconnected")
                            }
                        }
                    }

                    Action::TestItemsChanged(uri) => {
                        test_collection::send_test_items_changed(&client, uri);
                    }

                    // answered as cancelled already
                    Action::AnswerCollectTests { id, .. }
                        if !self.session.request_queue().incoming().is_pending(&id) => {}

                    Action::AnswerCollectTests { id, .. }
                        if self.session.is_shutdown_requested() =>
                    {
                        client.respond_err(
                            id,
                            ResponseError {
                                code: ErrorCode::ServerCancelled as i32,
                                message: "the server is shutting down".to_owned(),
                                data: None,
                            },
                        );
                    }

                    Action::AnswerCollectTests { id, keys } => {
                        match scheduler.dispatch(
                            api::answer_collect_tests(id.clone(), keys),
                            &mut self.session,
                            &client,
                        ) {
                            Ok(()) => {}
                            Err(TrySendError::Full(())) => {
                                client.respond_err(
                                    id,
                                    ResponseError {
                                        code: ErrorCode::RequestFailed as i32,
                                        message: "ty is busy: too many queued requests".to_owned(),
                                        data: None,
                                    },
                                );
                            }
                            Err(TrySendError::Disconnected(())) => {
                                anyhow::bail!("Worker pool disconnected")
                            }
                        }
                    }

                    Action::RescanProjects => {
                        api::changes::apply(
                            &mut self.session,
                            &client,
                            &[ty_project::watch::ChangeEvent::Rescan],
                        );
                    }

                    Action::ApplyFileSystemChanges(changes) => {
                        api::changes::apply(&mut self.session, &client, &changes);
                    }

                    Action::HoldRequest { request, revision } => {
                        self.session.hold_request(request, revision, &client);
                    }

                    Action::SuspendWorkspaceDiagnostics(suspended_request) => {
                        self.session.add_suspended_workspace_diagnostics_request(
                            *suspended_request,
                            &client,
                        );
                    }

                    Action::InitializeWorkspaces(workspaces_with_options) => {
                        self.session
                            .initialize_workspace_folders(&client, workspaces_with_options);
                        // We do this here after workspaces have been initialized
                        // so that the file watcher globs can take project search
                        // paths into account.
                        // self.try_register_file_watcher(&client);
                    }
                },
                Event::ProjectServer(incoming) => {
                    self.answer_project_server_request(incoming, &mut scheduler, &client)?;
                }
                Event::PollUvEnvironments { project_root } => {
                    self.session.poll_uv_sync(&client, &project_root);
                }
                Event::DeadlinePassed => {}
            }
        }

        Ok(())
    }

    /// Waits for the next message from the client or action.
    ///
    /// Returns `Ok(None)` if the client connection is closed.
    fn next_event(&mut self) -> Result<Option<Event>, crossbeam::channel::RecvError> {
        // Here rather than after each event, because every event ends up here next — including
        // the ones that end early — and a request held for a text the last event supplied
        // should not wait for the event after it.
        self.session.release_held_requests(&Client::new(
            self.main_loop_sender.clone(),
            self.connection.sender.clone(),
        ));

        self.session.send_due_diagnostic_refresh(&Client::new(
            self.main_loop_sender.clone(),
            self.connection.sender.clone(),
        ));

        self.session.start_due_test_work(&Client::new(
            self.main_loop_sender.clone(),
            self.connection.sender.clone(),
        ));

        if let Some(listener) = &mut self.project_server_listener {
            listener.publish_roots(self.session.workspaces().roots());
        }

        // Handle worker actions before dispatching more deferred requests, so the responses to
        // the requests already dispatched are not held behind a burst that is still replaying.
        if let Ok(event) = self.main_loop_receiver.try_recv() {
            return Ok(Some(event));
        }

        // We can't queue those into the main loop because that could result in reordering if
        // the `select` below picks a client message first.
        if let Some(deferred) = self.session.take_deferred_messages() {
            match &deferred {
                Message::Request(req) => {
                    tracing::debug!("Processing deferred request `{}`", req.method);
                }
                Message::Notification(notification) => {
                    tracing::debug!("Processing deferred notification `{}`", notification.method);
                }
                Message::Response(response) => {
                    tracing::debug!("Processing deferred response `{}`", response.id);
                }
            }

            return Ok(Some(Event::Message(deferred)));
        }

        let uv_sync = UvSyncWakeups(self.session.uv_sync_wakeups());
        uv_sync.select(
            &self.connection.receiver,
            &self.main_loop_receiver,
            self.session.next_deadline(),
        )
    }

    /// Schedules a `by` command line's request against a snapshot of this session.
    ///
    /// Twice, in the ordinary case. The first pass decides only whether this session may
    /// answer at all, and the second produces the answer — with a re-read of the file system
    /// in between, on this thread, because that is what makes the answer the caller's own:
    /// this session's picture of the file system is whatever the editor's watcher reported,
    /// and the caller is a process that can see the disk directly, so anything the watcher
    /// missed — a `git checkout` most of all — would otherwise be answered out of a tree that
    /// is no longer there.
    ///
    /// The order is the point. Re-reading walks every project in the session and makes the
    /// editor re-pull its diagnostics, which is far too much to spend on a request that was
    /// going to be refused for a configuration the two never shared.
    fn answer_project_server_request(
        &mut self,
        mut incoming: Box<project_server::Incoming>,
        scheduler: &mut Scheduler,
        client: &Client,
    ) -> crate::Result<()> {
        // said here, before the re-read and before the check, because what it tells the caller
        // is that this loop is running: a connection was accepted by a thread that would have
        // accepted it just the same had this loop been wedged, and the caller is sitting on a
        // check it could be running instead of waiting
        if !incoming.accepted {
            incoming.accepted = true;
            let token = incoming.token.clone();
            if let Err(error) = project_server::respond(
                &mut incoming.connection,
                &token,
                &project_server::protocol::Response::Accepted,
            ) {
                tracing::debug!("Failed to take a command-line request: {error}");
                return Ok(());
            }
        }

        if incoming.rescanned {
            api::changes::apply(&mut self.session, client, &[ChangeEvent::Rescan]);
        }

        let sender = self.main_loop_sender.clone();
        let task = Task::background(
            BackgroundSchedule::Worker,
            None,
            move |session: &Session| {
                // the snapshot is not read after an unwind: `project_server::run` catches the
                // panic and builds its answer without it
                let snapshot = AssertUnwindSafe(session.snapshot_session());

                Box::new(move |_client: &Client| {
                    let _span = tracing::debug_span!("project server request").entered();
                    let snapshot = snapshot.0;
                    let outcome =
                        project_server::run(&snapshot, &incoming.payload, incoming.rescanned);

                    let response = match outcome {
                        // back to the main loop to be re-read and then answered. the flag is set
                        // here rather than there so that the pass which set it is the pass that
                        // agreed the request was worth it
                        project_server::Outcome::NeedsRescan => {
                            incoming.rescanned = true;
                            requeue(&sender, incoming);
                            return;
                        }
                        project_server::Outcome::Answered(response) => response,
                    };

                    if project_server::is_retryable(&response) && incoming.attempts < RETRY_LIMIT {
                        incoming.attempts += 1;
                        requeue(&sender, incoming);
                        return;
                    }

                    let token = incoming.token.clone();
                    if let Err(error) =
                        project_server::respond(&mut incoming.connection, &token, &response)
                    {
                        tracing::debug!("Failed to answer a command-line request: {error}");
                    }
                })
            },
        );

        match scheduler.dispatch(task, &mut self.session, client) {
            Ok(()) => Ok(()),
            // the task owned the request's connection, and dropping it closes the connection,
            // which the caller takes as its cue to check for itself
            Err(TrySendError::Full(())) => {
                tracing::warn!(
                    capacity = MAX_QUEUED_REQUESTS,
                    "Worker queue is full, dropping a command-line request"
                );
                Ok(())
            }
            Err(TrySendError::Disconnected(())) => anyhow::bail!("Worker pool disconnected"),
        }
    }

    fn initialize(&mut self, client: &Client) {
        self.session
            .request_uninitialized_workspace_folder_configurations(client);
    }
}

/// Sends a request back to the main loop for another pass.
///
/// A failure means the main loop is gone and the process is on its way out; the caller sees
/// the connection close and checks for itself, which is the same thing every other failure
/// here leads to.
fn requeue(sender: &MainLoopSender, incoming: Box<project_server::Incoming>) {
    if sender.send(Event::ProjectServer(incoming)).is_err() {
        tracing::debug!("Dropping a command-line request: the main loop is gone");
    }
}

/// publishes the diagnostics of the open document `uri` at `version` from a worker, or from the
/// main loop when the worker queue is full: left unpublished, the document would show the
/// diagnostics of an older version until its next edit
fn dispatch_publish(
    scheduler: &mut Scheduler,
    session: &mut Session,
    client: &Client,
    uri: Uri,
    version: DocumentVersion,
) -> crate::Result<()> {
    let task = api::publish_document_diagnostics(uri.clone(), version);
    match scheduler.dispatch(task, session, client) {
        Ok(()) => Ok(()),
        Err(TrySendError::Full(())) => {
            tracing::warn!(
                capacity = MAX_QUEUED_REQUESTS,
                "Worker queue is full, publishing the diagnostics of {uri} from the main loop"
            );
            api::publish_document_diagnostics(uri, version).run_here(session, client);
            Ok(())
        }
        Err(TrySendError::Disconnected(())) => anyhow::bail!("Worker pool disconnected"),
    }
}

/// Dispatches a new request or retries one interrupted by Salsa.
///
/// Synchronous requests such as `shutdown` run directly on the main loop. Background
/// requests such as hover need a slot in the worker queue. If the queue is full, the
/// main loop replies to a new background request with `RequestFailed`. Waiting for a
/// slot would prevent the main loop from forwarding completed responses and could
/// cause the editor to time out waiting for `shutdown` during a restart.
///
/// An edit can also interrupt a completion that's already running. Normally we retry it.
/// If shutdown has started, we return `ContentModified` so we don't restart work that
/// shutdown just cancelled. We also return `ContentModified` if the queue is full.
/// Posting another retry could keep the main loop busy until a worker frees a slot.
fn dispatch_request(
    scheduler: &mut Scheduler,
    request: Request,
    session: &mut Session,
    client: &Client,
    attempt: RequestAttempt,
) -> crate::Result<()> {
    let id = request.id.clone();
    let task = api::request(request);
    let retry_error = match (&task, attempt) {
        (Task::Background(background), RequestAttempt::Retry) => background.cancellation_error,
        _ => None,
    };
    if session.is_shutdown_requested()
        && let Some(cancelled) = retry_error
    {
        client.respond_err(id, cancelled());
        return Ok(());
    }

    match scheduler.dispatch(task, session, client) {
        Ok(()) => Ok(()),
        Err(TrySendError::Full(())) => {
            tracing::warn!(
                %id,
                method = session.request_queue().incoming().method(&id),
                ?attempt,
                capacity = MAX_QUEUED_REQUESTS,
                "Worker queue is full, cannot schedule request"
            );
            let error = match retry_error {
                Some(cancelled) => cancelled(),
                None => ResponseError {
                    code: ErrorCode::RequestFailed as i32,
                    message: "ty is busy: too many queued requests".to_owned(),
                    data: None,
                },
            };
            client.respond_err(id, error);
            Ok(())
        }
        Err(TrySendError::Disconnected(())) => anyhow::bail!("Worker pool disconnected"),
    }
}

#[derive(Clone, Copy, Debug)]
enum RequestAttempt {
    Initial,
    Retry,
}

/// An action that should be performed on the main loop.
#[derive(Debug)]
pub(crate) enum Action {
    /// Send a response to the client
    SendResponse(lsp_server::Response),

    /// Retry a request that previously failed due to a salsa cancellation.
    RetryRequest(lsp_server::Request),

    /// Send a request from the server to the client.
    SendRequest(SendRequest),

    SuspendWorkspaceDiagnostics(Box<SuspendedWorkspaceDiagnosticRequest>),

    /// Keep a document request until the session holds the text it asks about.
    HoldRequest {
        request: lsp_server::Request,
        /// The session's revision when the request found its text missing.
        revision: u64,
    },

    /// publish the diagnostics of an open document from a worker
    PublishDiagnostics {
        uri: Uri,
        version: DocumentVersion,
    },

    /// work the django structure out in each database that has not, see
    /// `requests::django_structure::warm`
    WarmDjangoStructure,

    /// look at whether an edit changed the answer to `by/testItems`, see
    /// `requests::test_items::check_edits`
    CheckEditedTestItems,

    /// tell the client the answer to `by/testItems` changed, for the file or for the whole
    /// project, after the answers queued before it, see `session::test_collection`
    TestItemsChanged(Option<Uri>),

    /// answer the `by/collectTests` request `id` about the projects registered under `keys`,
    /// whose collections have finished, see `requests::collect_tests`
    AnswerCollectTests {
        id: RequestId,
        keys: Vec<SystemPathBuf>,
    },

    /// Re-read the file system, after the server itself changed something in it.
    RescanProjects,

    /// Apply what the session's own file system watcher saw.
    ApplyFileSystemChanges(Vec<ChangeEvent>),

    /// Initialize the workspace after the server received
    /// the options from the client.
    InitializeWorkspaces(Vec<(Uri, ClientOptions)>),
}

#[derive(Debug)]
pub(crate) enum Event {
    /// An incoming message from the LSP client.
    Message(lsp_server::Message),

    Action(Action),

    /// A request from a `by` command line, over the server's side channel.
    ProjectServer(Box<project_server::Incoming>),

    PollUvEnvironments {
        project_root: SystemPathBuf,
    },

    /// A held request has waited as long as it may, a diagnostic refresh is due, or a test
    /// collection is. Each is seen to on the way to the next event.
    DeadlinePassed,
}

pub(crate) struct SendRequest {
    pub(crate) method: String,
    pub(crate) params: serde_json::Value,
    pub(crate) response_handler: ClientResponseHandler,
}

impl std::fmt::Debug for SendRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SendRequest")
            .field("method", &self.method)
            .field("params", &self.params)
            .finish_non_exhaustive()
    }
}

/// Uv-environment wakeups for the currently active project databases.
struct UvSyncWakeups(Vec<(SystemPathBuf, crossbeam::channel::Receiver<()>)>);

impl UvSyncWakeups {
    /// Waits for a main-loop action, project wakeup, or client message, in that order — or until
    /// `deadline`, when a request is held or a diagnostic refresh is due.
    ///
    /// Polling uv can wait for worker database snapshots, so the actions the workers queued are
    /// handled before uv results are applied, and both before new requests are accepted.
    fn select(
        &self,
        connection: &crossbeam::channel::Receiver<Message>,
        main_loop: &MainLoopReceiver,
        deadline: Option<std::time::Instant>,
    ) -> Result<Option<Event>, crossbeam::channel::RecvError> {
        let mut select = crossbeam::channel::Select::new_biased();
        let main_loop_index = select.recv(main_loop);
        for (_, receiver) in &self.0 {
            select.recv(receiver);
        }
        let connection_index = select.recv(connection);
        let operation = match deadline {
            None => select.select(),
            Some(deadline) => match select.select_deadline(deadline) {
                Ok(operation) => operation,
                Err(crossbeam::channel::SelectTimeoutError) => {
                    return Ok(Some(Event::DeadlinePassed));
                }
            },
        };
        let index = operation.index();

        if index == main_loop_index {
            return operation.recv(main_loop).map(Some);
        }

        if let Some((project_root, receiver)) = index.checked_sub(1).and_then(|i| self.0.get(i)) {
            return operation.recv(receiver).map(|()| {
                Some(Event::PollUvEnvironments {
                    project_root: project_root.clone(),
                })
            });
        }

        debug_assert_eq!(index, connection_index);
        // Ignore disconnect errors, they're handled by the main loop (it will exit).
        Ok(operation.recv(connection).ok().map(Event::Message))
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::sync::Arc;

    use anyhow::Context as _;
    use crossbeam::channel::unbounded;
    use lsp_server::{ErrorCode, Message, Request};
    use lsp_types::{
        CompletionRequest, LanguageKind, Notification as _, PublishDiagnosticsNotification,
        PublishDiagnosticsParams, Request as _, Uri,
    };
    use ruff_db::system::{OsSystem, SystemPath};
    use serde_json::json;

    use super::{Action, Event, RequestAttempt, dispatch_publish, dispatch_request};
    use crate::capabilities::ResolvedClientCapabilities;
    use crate::server::schedule::{BackgroundSchedule, Scheduler, Task};
    use crate::session::client::Client;
    use crate::session::{ClientName, ClientOptions, InitializationOptions, Session};
    use crate::{ByProgram, PositionEncoding, TextDocument};

    #[test]
    fn shutdown_finishes_pending_completion_retry() -> anyhow::Result<()> {
        // the session's default workspace is the working directory, which a uri names only where
        // it is absolute on the platform, as a memory file system's `/` is not on windows
        let directory = tempfile::tempdir()?;
        let working_directory =
            SystemPath::from_std_path(directory.path()).context("UTF-8 working directory")?;
        let mut session = Session::new(
            ResolvedClientCapabilities::empty(),
            None,
            PositionEncoding::default(),
            vec![],
            InitializationOptions::default(),
            Arc::new(OsSystem::new(working_directory)),
            ClientName::Other,
            true,
            false,
            Arc::new(ByProgram::default()),
        )?;
        // A retry that reaches the worker would return InvalidParams for this unopened file.
        let request = Request::new(
            42.into(),
            CompletionRequest::METHOD.to_string(),
            json!({"textDocument": {"uri": "file:///example.py"}, "position": {"line": 0, "character": 0}}),
        );
        let id = request.id.clone();
        session
            .request_queue_mut()
            .incoming_mut()
            .register(id.clone(), request.method.clone());
        session.set_shutdown_requested(true);

        let (sender, actions) = unbounded();
        let (writer, _messages) = unbounded();
        let client = Client::new(sender, writer);
        let mut scheduler = Scheduler::new(NonZeroUsize::MIN);
        dispatch_request(
            &mut scheduler,
            request,
            &mut session,
            &client,
            RequestAttempt::Retry,
        )?;
        drop(scheduler);

        let Event::Action(Action::SendResponse(response)) = actions.try_recv()? else {
            anyhow::bail!("expected a response to the pending completion request");
        };
        assert_eq!(response.id, id);
        assert_eq!(
            response.response_result.unwrap_err().code,
            ErrorCode::ContentModified as i32
        );
        assert!(actions.is_empty());
        Ok(())
    }

    /// a full worker queue publishes the diagnostics of a document from the main loop, rather
    /// than leave it showing those of an older version
    #[test]
    fn a_full_worker_queue_publishes_from_the_main_loop() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let root = SystemPath::from_std_path(directory.path()).context("UTF-8 project path")?;
        let root_uri = Uri::from_file_path(root.as_std_path())
            .ok()
            .context("project URI")?;
        let main = root.join("main.py");
        let main_uri = Uri::from_file_path(main.as_std_path())
            .ok()
            .context("module URI")?;
        let text = "x: int = \"one\"\n";
        std::fs::write(main.as_std_path(), text)?;

        let (sender, _actions) = unbounded();
        let (writer, messages) = unbounded();
        let client = Client::new(sender, writer);
        let mut session = Session::new(
            ResolvedClientCapabilities::empty(),
            None,
            PositionEncoding::default(),
            vec![root_uri.clone()],
            InitializationOptions::default(),
            Arc::new(OsSystem::new(root)),
            ClientName::Other,
            true,
            false,
            Arc::new(ByProgram::default()),
        )?;
        session.initialize_workspace_folders(&client, vec![(root_uri, ClientOptions::default())]);
        session.open_text_document(
            &client,
            TextDocument::new(main_uri.clone(), text.to_string(), 1, &LanguageKind::Python),
        );

        // the one worker waits for the test, and the queue's one place is taken
        let mut scheduler = Scheduler::with_worker_queue(NonZeroUsize::MIN, 1);
        let (started, has_started) = crossbeam::channel::bounded(1);
        let (release, released) = crossbeam::channel::bounded::<()>(0);
        let waiting = Task::background(BackgroundSchedule::Worker, None, move |_| {
            Box::new(move |_| {
                started.send(()).ok();
                released.recv().ok();
            })
        });
        scheduler
            .dispatch(waiting, &mut session, &client)
            .context("a free worker")?;
        has_started.recv()?;
        let queued = Task::background(BackgroundSchedule::Worker, None, |_| Box::new(|_| {}));
        scheduler
            .dispatch(queued, &mut session, &client)
            .context("room in the queue")?;

        dispatch_publish(&mut scheduler, &mut session, &client, main_uri.clone(), 1)?;
        let published: Vec<PublishDiagnosticsParams> = messages
            .try_iter()
            .filter_map(|message| match message {
                Message::Notification(notification)
                    if notification.method == PublishDiagnosticsNotification::METHOD.as_str() =>
                {
                    serde_json::from_value(notification.params).ok()
                }
                _ => None,
            })
            .collect();
        drop(release);
        drop(scheduler);

        let [published] = published.as_slice() else {
            anyhow::bail!("expected one publish, got {published:?}");
        };
        assert_eq!(published.uri, main_uri);
        assert_eq!(published.version, Some(1));
        assert_eq!(published.diagnostics.len(), 1);
        Ok(())
    }
}
