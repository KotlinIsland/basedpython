//! Testing server for the ty language server.
//!
//! This module provides mock server infrastructure for testing LSP functionality using a
//! temporary directory on the real filesystem.
//!
//! The design is inspired by the Starlark LSP test server but adapted for ty server architecture.
//!
//! To get started, use the [`TestServerBuilder`] to configure the server with workspace folders,
//! enable or disable specific client capabilities, and add test files. Then, use the [`build`]
//! method to create the [`TestServer`]. This will start the server and perform the initialization
//! handshake. It might be useful to call [`wait_until_workspaces_are_initialized`] to ensure that
//! the server side initialization is complete before sending any requests.
//!
//! Once the setup is done, you can use the server to [`send_request`] and [`send_notification`] to
//! send messages to the server and [`await_response`], [`await_request`], and
//! [`await_notification`] to wait for responses, requests, and notifications from the server.
//!
//! The [`Drop`] implementation of the [`TestServer`] ensures that the server is shut down
//! gracefully using the LSP protocol. It also asserts that all messages sent by the server
//! have been handled by the test client before the server is dropped.
//!
//! [`build`]: TestServerBuilder::build
//! [`wait_until_workspaces_are_initialized`]: TestServer::wait_until_workspaces_are_initialized
//! [`send_request`]: TestServer::send_request
//! [`send_notification`]: TestServer::send_notification
//! [`await_response`]: TestServer::await_response
//! [`await_request`]: TestServer::await_request
//! [`await_notification`]: TestServer::await_notification

mod alignment_groups;
mod api_lock;
mod build_output;
mod build_trees;
mod call_hierarchy;
mod change_signature;
mod check_workspace;
mod classified_references;
mod closed_documents;
mod code_actions;
mod code_lenses;
mod command_line;
mod commands;
mod complete_statement;
mod completions;
mod configuration;
mod data_flow;
mod declaration;
mod diagnostic_snapshots;
mod django_structure;
mod django_templates;
mod docstring_stub;
mod endpoints;
mod evaluatable_expression;
mod expression_types;
mod file_watching;
mod folding_range;
mod format;
mod git_merge;
mod goto_definition;
mod hover;
mod implementation;
mod inherited_members;
mod initialize;
mod injections;
mod inlay_hint_catalog;
mod inlay_hints;
mod input_status;
mod lint;
mod lint_rules;
mod merge_conflicts;
mod move_symbol;
mod named_text;
mod notebook;
mod on_type_formatting;
mod options_schema;
mod override_members;
mod pasted_imports;
mod playwright_locator;
mod program_model;
mod project_server;
mod publish_diagnostics;
mod pull_diagnostics;
mod refactors;
mod rename;
mod rules;
mod script_preparation;
mod semantic_tokens;
mod signature_help;
mod stub_counterparts;
mod super_members;
mod suppression_codes;
mod syntax_outline;
mod test_cases;
mod test_collection;
mod test_subjects;
mod transpile;
mod type_hierarchy;
mod usage_counts;
mod will_rename_files;
mod workspace_folders;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::num::NonZeroUsize;
#[cfg(unix)]
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;
use std::{fmt, fs};

use anyhow::{Context, Result, anyhow};
use crossbeam::channel::RecvTimeoutError;
use insta::internals::SettingsBindDropGuard;
use lsp_server::{Connection, Message, RequestId, Response, ResponseError};
use lsp_types::{
    ClientCapabilities, CompletionItem, CompletionParams, CompletionRequest, CompletionResponse,
    CompletionTriggerKind, ConfigurationParams, ConfigurationRequest, DefinitionParams,
    DefinitionRequest, DefinitionResponse, DiagnosticClientCapabilities,
    DidChangeTextDocumentNotification, DidChangeTextDocumentParams,
    DidChangeWatchedFilesClientCapabilities, DidChangeWatchedFilesNotification,
    DidChangeWatchedFilesParams, DidChangeWatchedFilesRegistrationOptions,
    DidChangeWorkspaceFoldersNotification, DidChangeWorkspaceFoldersParams,
    DidCloseTextDocumentNotification, DidCloseTextDocumentParams, DidOpenTextDocumentNotification,
    DidOpenTextDocumentParams, DidSaveTextDocumentNotification, DidSaveTextDocumentParams,
    DocumentDiagnosticParams, DocumentDiagnosticReport, DocumentDiagnosticRequest,
    DocumentSymbolParams, DocumentSymbolResponse, ExitNotification, FileChangeType, FileEvent,
    FileSystemWatcher, FoldingRange, FoldingRangeParams, Hover, HoverParams, HoverRequest,
    InitializeParams, InitializeRequest, InitializeResult, InitializedNotification,
    InitializedParams, InlayHint, InlayHintClientCapabilities, InlayHintParams, InlayHintRequest,
    LanguageKind, Notification, PartialResultParams, Position, PrepareRenameRequest,
    PreviousResultId, PublishDiagnosticsClientCapabilities, Range, RegistrationRequest, Request,
    SemanticTokens, ShutdownRequest, SignatureHelp, SignatureHelpParams, SignatureHelpRequest,
    SignatureHelpTriggerKind, TextDocumentClientCapabilities, TextDocumentContentChangeEvent,
    TextDocumentIdentifier, TextDocumentItem, TextDocumentPositionParams, UnregistrationRequest,
    Uri, VersionedTextDocumentIdentifier, WorkDoneProgressParams, WorkspaceClientCapabilities,
    WorkspaceDiagnosticParams, WorkspaceDiagnosticReport, WorkspaceDiagnosticRequest,
    WorkspaceEdit, WorkspaceFolder, WorkspaceFoldersChangeEvent, WorkspaceFoldersInitializeParams,
};
use lsp_types::{FileRename, WillRenameFilesRequest};
#[cfg(feature = "test-uv")]
use ruff_db::system::System as _;
use ruff_db::system::{
    Command, CommandExecutor, OsSystem, SystemPath, SystemPathBuf, SystemVirtualPath, TestSystem,
};
use rustc_hash::FxHashMap;
use serde_json::{Value, json};
use tempfile::TempDir;
use ty_project::UseUv;
use ty_project::metadata::pyproject::ConfigurationNames;
#[cfg(feature = "test-uv")]
use ty_project::uv_test_env_vars;
use ty_server::{ByProgram, ClientOptions, CommandLine, LogLevel, Server, init_logging};

/// How long to wait for what the server is going to send, when no test says otherwise.
///
/// A message that comes ends the wait, so only a test that fails waits this long, and the limit is
/// for a machine too busy to run the server for seconds at a time. A test that checks that nothing
/// comes uses a short wait of its own, since it waits all of it each time it passes.
pub(crate) const PATIENCE: Duration = Duration::from_mins(1);

/// Number of times to retry receiving a message before giving up
const RETRY_COUNT: usize = 5;

static INIT_TRACING: OnceLock<()> = OnceLock::new();

/// Setup tracing for the test server.
///
/// This will make sure that the tracing subscriber is initialized only once, so that running
/// multiple tests does not cause multiple subscribers to be registered.
fn setup_tracing() {
    INIT_TRACING.get_or_init(|| {
        init_logging(LogLevel::Debug, None);
    });
}

/// The text hash as a client computes it for a request's `textHash`, written out again here
/// rather than borrowed from the server, so that the two are held to the definition rather than
/// to each other: FNV-1a, 64 bits, over UTF-16 code units, every line ending counted as one `\n`.
pub(crate) fn text_hash(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let normalised = text.replace("\r\n", "\n").replace('\r', "\n");
    for unit in normalised.encode_utf16() {
        for byte in unit.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

/// Errors when receiving a notification or request from the server.
#[derive(thiserror::Error, Debug)]
pub(crate) enum ServerMessageError {
    #[error("waiting for message timed out")]
    Timeout,

    #[error("server disconnected")]
    ServerDisconnected,

    #[error("Failed to deserialize message body: {0}")]
    DeserializationError(#[from] serde_json::Error),
}

impl From<ReceiveError> for ServerMessageError {
    fn from(value: ReceiveError) -> Self {
        match value {
            ReceiveError::Timeout => Self::Timeout,
            ReceiveError::ServerDisconnected => Self::ServerDisconnected,
        }
    }
}

/// Errors when receiving a response from the server.
#[derive(thiserror::Error, Debug)]
pub(crate) enum AwaitResponseError {
    /// The response came back, but was an error response, not a successful one.
    #[error("request failed because the server replied with an error: {0:?}")]
    RequestFailed(ResponseError),

    #[error("received multiple responses for the same request ID: {0:#?}")]
    MultipleResponses(Box<[Response]>),

    #[error("waiting for response timed out")]
    Timeout,

    #[error("server disconnected")]
    ServerDisconnected,

    #[error("failed to deserialize response result: {0}")]
    DeserializationError(#[from] serde_json::Error),
}

/// whether the server cancelled a diagnostic request and asks the client to send it again
fn asks_to_retrigger(error: &ResponseError) -> bool {
    error.code == lsp_server::ErrorCode::ServerCancelled as i32
        && error
            .data
            .clone()
            .and_then(|data| {
                serde_json::from_value::<lsp_types::DiagnosticServerCancellationData>(data).ok()
            })
            .is_some_and(|data| data.retrigger_request)
}

impl From<ReceiveError> for AwaitResponseError {
    fn from(err: ReceiveError) -> Self {
        match err {
            ReceiveError::Timeout => Self::Timeout,
            ReceiveError::ServerDisconnected => Self::ServerDisconnected,
        }
    }
}

#[derive(thiserror::Error, Debug)]
pub(crate) enum ReceiveError {
    #[error("waiting for message timed out")]
    Timeout,

    #[error("server disconnected")]
    ServerDisconnected,
}

/// A message received from the server, as [`TestServer::arrivals`] records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Arrival {
    /// A request, by its method
    Request(String),
    /// The response to the request with this ID
    Response(RequestId),
    /// A notification, by its method
    Notification(String),
}

/// A test server for the ty language server that provides helpers for sending requests,
/// correlating responses, and handling notifications.
pub(crate) struct TestServer {
    /// The thread that's actually running the server.
    ///
    /// This is an [`Option`] so that the join handle can be taken out when the server is dropped,
    /// allowing the server thread to be joined and cleaned up properly.
    server_thread: Option<JoinHandle<()>>,

    /// Connection to communicate with the server.
    ///
    /// This is an [`Option`] so that it can be taken out when the server is dropped, allowing
    /// the connection to be cleaned up properly.
    client_connection: Option<Connection>,

    /// Test context that provides the project root directory that holds all test files.
    ///
    /// This directory is automatically cleaned up when the [`TestServer`] is dropped, unless a
    /// server started after it on the same files holds it too.
    test_context: Rc<TestContext>,

    /// Incrementing counter to automatically generate request IDs
    request_counter: i32,

    /// A mapping of request IDs to responses received from the server.
    ///
    /// Valid responses contain exactly one response but may contain multiple responses
    /// when the server sends multiple responses for a single request.
    /// The responses are guaranteed to never be empty.
    responses: FxHashMap<RequestId, smallvec::SmallVec<[Response; 1]>>,

    /// An ordered queue of all the notifications received from the server
    notifications: VecDeque<lsp_server::Notification>,

    /// An ordered queue of all the requests received from the server
    requests: VecDeque<lsp_server::Request>,

    /// Every message received from the server, in the order it arrived
    arrivals: Vec<Arrival>,

    /// The response from server initialization
    initialize_response: Option<InitializeResult>,

    /// Workspace configurations for `workspace/configuration` requests
    workspace_configurations: HashMap<Uri, ClientOptions>,

    /// Whether a Shutdown request has been sent by the test
    /// and the exit sequence should be skipped during `Drop`
    shutdown_requested: bool,
}

impl TestServer {
    /// Create a new test server with the given workspace configurations
    #[expect(
        clippy::too_many_arguments,
        reason = "one caller, the builder, which has each of these to hand"
    )]
    fn new(
        workspaces: Vec<(WorkspaceFolder, Option<ClientOptions>)>,
        test_context: Rc<TestContext>,
        capabilities: ClientCapabilities,
        initialization_options: Option<Value>,
        env_vars: Vec<(String, Option<String>)>,
        project_server_directory: Option<SystemPathBuf>,
        watch_file_system: bool,
        by: ByProgram,
        current_directory: Option<&SystemPath>,
        held_commands: Option<crossbeam::channel::Receiver<()>>,
        worker_threads: NonZeroUsize,
    ) -> Self {
        setup_tracing();

        tracing::debug!("Starting test client with capabilities {:#?}", capabilities);

        let (server_connection, client_connection) = Connection::memory();

        // the test's directory is the server's working directory, unless the test chose one
        // inside it
        let os_system = OsSystem::new(match current_directory {
            Some(directory) => test_context.root().join(directory),
            None => test_context.root().to_path_buf(),
        });

        // Create test system and set environment variable overrides
        let test_system = TestSystem::new(os_system.clone());
        let test_system = Arc::new(match held_commands {
            Some(released) => test_system.with_command_executor(HeldCommands {
                released,
                system: os_system,
            }),
            None => test_system,
        });
        test_system.clear_env_vars();
        for (name, value) in env_vars {
            match value {
                Some(value) => {
                    test_system.set_env_var(name, value);
                }
                None => test_system.remove_env_var(name),
            }
        }

        // Start the server in a separate thread
        let server_thread = std::thread::spawn(move || {
            match Server::new(
                worker_threads,
                server_connection,
                test_system,
                true,
                project_server_directory,
                watch_file_system,
                Arc::new(by),
            ) {
                Ok(server) => {
                    if let Err(err) = server.run() {
                        panic!("Server stopped with error: {err:?}");
                    }
                }
                Err(err) => {
                    panic!("Failed to create server: {err:?}");
                }
            }
        });

        let workspace_folders = workspaces
            .iter()
            .map(|(folder, _)| folder.clone())
            .collect::<Vec<_>>();

        let workspace_configurations = workspaces
            .into_iter()
            .map(|(folder, options)| (folder.uri, options.unwrap_or_default()))
            .collect::<HashMap<_, _>>();

        Self {
            server_thread: Some(server_thread),
            client_connection: Some(client_connection),
            test_context,
            request_counter: 0,
            responses: FxHashMap::default(),
            notifications: VecDeque::new(),
            requests: VecDeque::new(),
            arrivals: Vec::new(),
            initialize_response: None,
            workspace_configurations,
            shutdown_requested: false,
        }
        .initialize(workspace_folders, capabilities, initialization_options)
    }

    /// Perform LSP initialization handshake
    fn initialize(
        mut self,
        workspace_folders: Vec<WorkspaceFolder>,
        capabilities: ClientCapabilities,
        initialization_options: Option<Value>,
    ) -> Self {
        let init_params = InitializeParams {
            capabilities,
            workspace_folders_initialize_params: WorkspaceFoldersInitializeParams {
                workspace_folders: Some(workspace_folders.into()),
            },
            initialization_options,
            ..Default::default()
        };

        let init_request_id = self.send_request::<InitializeRequest>(init_params);
        self.initialize_response = Some(self.await_response::<InitializeRequest>(&init_request_id));
        self.send_notification::<InitializedNotification>(InitializedParams {});

        self
    }

    /// Wait until the server has initialized all workspaces.
    ///
    /// This will wait until the client receives a `workspace/configuration` request from the
    /// server, and handles the request.
    ///
    /// This should only be called if the server is expected to send this request.
    #[track_caller]
    pub(crate) fn wait_until_workspaces_are_initialized(mut self) -> Self {
        let (request_id, params) = self.await_request::<ConfigurationRequest>();
        self.handle_workspace_configuration_request(request_id, &params);
        self
    }

    /// Drain all messages from the server.
    fn drain_messages(&mut self) {
        // Don't wait too long to drain the messages, as this is called in the `Drop`
        // implementation which happens everytime the test ends.
        while let Ok(()) = self.receive(Some(Duration::from_millis(10))) {}
    }

    /// Validate that there are no pending messages from the server.
    ///
    /// This should be called before the test server is dropped to ensure that all server messages
    /// have been properly consumed by the test. If there are any pending messages, this will panic
    /// with detailed information about what was left unconsumed.
    #[track_caller]
    fn assert_no_pending_messages(&self) {
        let mut errors = Vec::new();

        if !self.responses.is_empty() {
            errors.push(format!("Unclaimed responses: {:#?}", self.responses));
        }

        if !self.notifications.is_empty() {
            errors.push(format!(
                "Unclaimed notifications: {:#?}",
                self.notifications
            ));
        }

        if !self.requests.is_empty() {
            errors.push(format!("Unclaimed requests: {:#?}", self.requests));
        }

        assert!(
            errors.is_empty(),
            "Test server has pending messages that were not consumed by the test:\n{}",
            errors.join("\n")
        );
    }

    /// Generate a new request ID
    fn next_request_id(&mut self) -> RequestId {
        self.request_counter += 1;
        RequestId::from(self.request_counter)
    }

    /// Send a message to the server.
    ///
    /// # Panics
    ///
    /// If the server is still running but the client connection got dropped, or if the server
    /// exited unexpectedly or panicked.
    #[track_caller]
    fn send(&mut self, message: Message) {
        if self
            .client_connection
            .as_ref()
            .unwrap()
            .sender
            .send(message)
            .is_err()
        {
            self.panic_on_server_disconnect();
        }
    }

    /// Send a request to the server and return the request ID.
    ///
    /// The caller can use this ID to later retrieve the response using [`await_response`].
    ///
    /// [`await_response`]: TestServer::await_response
    pub(crate) fn send_request<R>(&mut self, params: R::Params) -> RequestId
    where
        R: Request,
    {
        // Track if an Exit notification is being sent
        if R::METHOD == lsp_types::ShutdownRequest::METHOD {
            self.shutdown_requested = true;
        }

        let id = self.next_request_id();
        tracing::debug!("Client sends request `{}` with ID {}", R::METHOD, id);
        let request = lsp_server::Request::new(id.clone(), R::METHOD.to_string(), params);
        self.send(Message::Request(request));
        id
    }

    /// Send a request by method name alone, with params written as json, for a test that asks
    /// the same thing of several methods.
    pub(crate) fn send_request_named(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> RequestId {
        let id = self.next_request_id();
        tracing::debug!("Client sends request `{method}` with ID {id}");
        let request = lsp_server::Request::new(id.clone(), method.to_string(), params);
        self.send(Message::Request(request));
        id
    }

    /// Send a notification to the server.
    pub(crate) fn send_notification<N>(&mut self, params: N::Params)
    where
        N: Notification,
    {
        let notification = lsp_server::Notification::new(N::METHOD.to_string(), params);
        tracing::debug!("Client sends notification `{}`", N::METHOD);
        self.send(Message::Notification(notification));
    }

    /// Wait for a server response corresponding to the given request ID.
    ///
    /// This should only be called if a request was already sent to the server via [`send_request`]
    /// which returns the request ID that should be used here.
    ///
    /// This method will remove the response from the internal data structure, so it can only be
    /// called once per request ID.
    ///
    /// # Panics
    ///
    /// If the server didn't send a response, the response failed with an error code, failed to deserialize,
    /// or the server responded twice. Use [`Self::try_await_response`] if you want a non-panicking version.
    ///
    /// [`send_request`]: TestServer::send_request
    #[track_caller]
    pub(crate) fn await_response<R>(&mut self, id: &RequestId) -> R::Result
    where
        R: Request,
    {
        self.try_await_response::<R>(id, None)
            .unwrap_or_else(|err| panic!("Failed to receive response for request {id}: {err}"))
    }

    #[track_caller]
    pub(crate) fn send_request_await<R>(&mut self, params: R::Params) -> R::Result
    where
        R: Request,
    {
        let id = self.send_request::<R>(params);
        self.try_await_response::<R>(&id, None)
            .unwrap_or_else(|err| panic!("Failed to receive response for request {id}: {err}"))
    }

    /// Wait for a server response corresponding to the given request ID.
    ///
    /// This should only be called if a request was already sent to the server via [`send_request`]
    /// which returns the request ID that should be used here.
    ///
    /// This method will remove the response from the internal data structure, so it can only be
    /// called once per request ID.
    ///
    /// [`send_request`]: TestServer::send_request
    pub(crate) fn try_await_response<R>(
        &mut self,
        id: &RequestId,
        timeout: Option<Duration>,
    ) -> Result<R::Result, AwaitResponseError>
    where
        R: Request,
    {
        loop {
            if let Some(mut responses) = self.responses.remove(id) {
                if responses.len() > 1 {
                    return Err(AwaitResponseError::MultipleResponses(
                        responses.into_boxed_slice(),
                    ));
                }

                let response = responses.pop().unwrap();

                match response.response_result {
                    Ok(result) => {
                        return Ok(serde_json::from_value::<R::Result>(result)?);
                    }
                    Err(err) => {
                        return Err(AwaitResponseError::RequestFailed(err));
                    }
                }
            }

            self.receive(timeout)?;
        }
    }

    /// Wait for a notification of the specified type from the server and return its parameters.
    ///
    /// The caller should ensure that the server is expected to send this notification type. It
    /// will keep polling the server for this notification up to 10 times before giving up after
    /// which it will return an error. It will also return an error if the notification is not
    /// received within `recv_timeout` duration.
    ///
    /// This method will remove the notification from the internal data structure, so it should
    /// only be called if the notification is expected to be sent by the server.
    ///
    /// # Panics
    ///
    /// If the server doesn't send the notification within the default timeout or
    /// the notification failed to deserialize. Use [`Self::try_await_notification`] for
    /// a panic-free alternative.
    #[track_caller]
    pub(crate) fn await_notification<N: Notification>(&mut self) -> N::Params {
        match self.try_await_notification::<N>(None) {
            Ok(result) => result,
            Err(err) => {
                panic!("Failed to receive notification `{}`: {err}", N::METHOD)
            }
        }
    }

    /// Wait for a notification of the specified type from the server and return its parameters.
    ///
    /// The caller should ensure that the server is expected to send this notification type. It
    /// will keep polling the server for this notification up to 10 times before giving up after
    /// which it will return an error. It will also return an error if the notification is not
    /// received within `recv_timeout` duration.
    ///
    /// This method will remove the notification from the internal data structure, so it should
    /// only be called if the notification is expected to be sent by the server.
    pub(crate) fn try_await_notification<N: Notification>(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<N::Params, ServerMessageError> {
        for retry_count in 0..RETRY_COUNT {
            if retry_count > 0 {
                tracing::info!("Retrying to receive `{}` notification", N::METHOD);
            }
            let notification = self
                .notifications
                .iter()
                .position(|notification| N::METHOD.as_str() == notification.method)
                .and_then(|index| self.notifications.remove(index));
            if let Some(notification) = notification {
                let params = serde_json::from_value(notification.params)?;
                return Ok(params);
            }

            self.receive(timeout)?;
        }

        Err(ServerMessageError::Timeout)
    }

    /// Collects `N` publish diagnostic notifications into a map, indexed by the document URI.
    ///
    /// ## Panics
    /// If there are multiple publish diagnostics notifications for the same document.
    #[track_caller]
    pub(crate) fn collect_publish_diagnostic_notifications(
        &mut self,
        count: usize,
    ) -> BTreeMap<Uri, Vec<lsp_types::Diagnostic>> {
        let mut results = BTreeMap::default();

        for _ in 0..count {
            let notification =
                self.await_notification::<lsp_types::PublishDiagnosticsNotification>();

            if let Some(existing) =
                results.insert(notification.uri.clone(), notification.diagnostics)
            {
                panic!(
                    "Received multiple publish diagnostic notifications for {uri}: ({existing:#?})",
                    uri = notification.uri
                );
            }
        }

        results
    }

    /// Wait for a request of the specified type from the server and return the request ID and
    /// parameters.
    ///
    /// The caller should ensure that the server is expected to send this request type. It will
    /// keep polling the server for this request up to 10 times before giving up after which it
    /// will return an error. It can also return an error if the request is not received within
    /// `recv_timeout` duration.
    ///
    /// This method will remove the request from the internal data structure, so it should only be
    /// called if the request is expected to be sent by the server.
    ///
    /// # Panics
    ///
    /// If receiving the request fails.
    #[track_caller]
    pub(crate) fn await_request<R: Request>(&mut self) -> (RequestId, R::Params) {
        match self.try_await_request::<R>(None) {
            Ok(result) => result,
            Err(err) => {
                panic!("Failed to receive server request `{}`: {err}", R::METHOD)
            }
        }
    }

    /// Wait for and acknowledge a server-requested diagnostic refresh.
    pub(crate) fn await_diagnostic_refresh(&mut self) {
        let (id, ()) = self.await_request::<lsp_types::DiagnosticRefreshRequest>();
        self.send(Message::Response(Response::new_ok(id, ())));
    }

    /// Acknowledges a diagnostic refresh if the server requests one within `timeout`, and says
    /// whether it did.
    pub(crate) fn try_await_diagnostic_refresh(&mut self, timeout: Duration) -> bool {
        match self.try_await_request::<lsp_types::DiagnosticRefreshRequest>(Some(timeout)) {
            Ok((id, ())) => {
                self.send(Message::Response(Response::new_ok(id, ())));
                true
            }
            Err(ServerMessageError::Timeout) => false,
            Err(error) => panic!("Failed to receive a diagnostic refresh: {error}"),
        }
    }

    /// Acknowledge a successful server-to-client request.
    pub(crate) fn acknowledge_request(&mut self, id: RequestId) {
        self.send(Message::Response(Response::new_ok(id, ())));
    }

    pub(crate) fn watcher_registration_request(
        &mut self,
    ) -> Result<(RequestId, String, Vec<FileSystemWatcher>)> {
        let (request_id, params) = self.await_request::<RegistrationRequest>();
        let [registration] = params.registrations.as_slice() else {
            anyhow::bail!("expected exactly one file watcher registration");
        };
        anyhow::ensure!(
            registration.method == "workspace/didChangeWatchedFiles",
            "unexpected registration method: {}",
            registration.method
        );
        let options: DidChangeWatchedFilesRegistrationOptions = serde_json::from_value(
            registration
                .register_options
                .clone()
                .context("expected file watcher options")?,
        )?;
        Ok((request_id, registration.id.clone(), options.watchers))
    }

    pub(crate) fn acknowledge_unregistration(&mut self) -> Result<String> {
        let (request_id, params) = self.await_request::<UnregistrationRequest>();
        let [unregistration] = params.unregisterations.as_slice() else {
            anyhow::bail!("expected exactly one unregistration");
        };
        let registration_id = unregistration.id.clone();
        self.acknowledge_request(request_id);
        Ok(registration_id)
    }

    /// Checks server-created progress with matching begin, report, and end notifications.
    #[cfg(feature = "test-uv")]
    #[track_caller]
    pub(crate) fn assert_work_done_progress(
        &mut self,
        expected_title: &str,
    ) -> Result<lsp_types::WorkDoneProgressEnd> {
        let (request_id, progress) =
            self.await_request::<lsp_types::WorkDoneProgressCreateRequest>();
        self.send(Message::Response(Response::new_ok(request_id, ())));

        let begin = self.await_notification::<lsp_types::ProgressNotification>();
        assert_eq!(begin.token, progress.token);
        assert_eq!(begin.value["kind"], "begin");
        let begin: lsp_types::WorkDoneProgressBegin = serde_json::from_value(begin.value)?;
        assert_eq!(begin.title, expected_title);

        loop {
            let notification = self.await_notification::<lsp_types::ProgressNotification>();
            assert_eq!(notification.token, progress.token);
            if notification.value["kind"] == "report" {
                let _: lsp_types::WorkDoneProgressReport =
                    serde_json::from_value(notification.value)?;
            } else {
                assert_eq!(notification.value["kind"], "end");
                return Ok(serde_json::from_value(notification.value)?);
            }
        }
    }

    /// Wait for a request of the specified type from the server and return the request ID and
    /// parameters.
    ///
    /// The caller should ensure that the server is expected to send this request type. It will
    /// keep polling the server for this request up to 10 times before giving up after which it
    /// will return an error. It can also return an error if the request is not received within
    /// `recv_timeout` duration.
    ///
    /// This method will remove the request from the internal data structure, so it should only be
    /// called if the request is expected to be sent by the server.
    #[track_caller]
    pub(crate) fn try_await_request<R: Request>(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<(RequestId, R::Params), ServerMessageError> {
        for retry_count in 0..RETRY_COUNT {
            if retry_count > 0 {
                tracing::info!("Retrying to receive `{}` request", R::METHOD);
            }
            let request = self
                .requests
                .iter()
                .position(|request| R::METHOD.as_str() == request.method)
                .and_then(|index| self.requests.remove(index));
            if let Some(request) = request {
                let params = serde_json::from_value(request.params)?;
                return Ok((request.id, params));
            }

            self.receive(timeout)?;
        }
        Err(ServerMessageError::Timeout)
    }

    /// Receive a message from the server.
    ///
    /// It will wait for `timeout` duration for a message to arrive. If no message is received
    /// within that time, it will return an error.
    ///
    /// If `timeout` is `None`, it will wait for [`PATIENCE`].
    fn receive(&mut self, timeout: Option<Duration>) -> Result<(), ReceiveError> {
        let receiver = self.client_connection.as_ref().unwrap().receiver.clone();
        let message =
            receiver
                .recv_timeout(timeout.unwrap_or(PATIENCE))
                .map_err(|err| match err {
                    RecvTimeoutError::Disconnected => ReceiveError::ServerDisconnected,
                    RecvTimeoutError::Timeout => ReceiveError::Timeout,
                })?;

        self.handle_message(message);

        for message in receiver.try_iter() {
            self.handle_message(message);
        }

        Ok(())
    }

    /// Handle the incoming message from the server.
    ///
    /// This method will store the message as follows:
    /// - Requests are stored in `self.requests`
    /// - Responses are stored in `self.responses` with the request ID as the key
    /// - Notifications are stored in `self.notifications`
    fn handle_message(&mut self, message: Message) {
        self.arrivals.push(match &message {
            Message::Request(request) => Arrival::Request(request.method.clone()),
            Message::Response(response) => Arrival::Response(response.id.clone()),
            Message::Notification(notification) => {
                Arrival::Notification(notification.method.clone())
            }
        });
        match message {
            Message::Request(request) => {
                tracing::debug!("Received server request `{}`", &request.method);
                self.requests.push_back(request);
            }
            Message::Response(response) => {
                tracing::debug!("Received server response for request {}", &response.id);
                self.responses
                    .entry(response.id.clone())
                    .or_default()
                    .push(response);
            }
            Message::Notification(notification) => {
                tracing::debug!("Received notification `{}`", &notification.method);
                self.notifications.push_back(notification);
            }
        }
    }

    /// Every message received from the server so far, in the order it arrived
    #[cfg(unix)]
    pub(crate) fn arrivals(&self) -> &[Arrival] {
        &self.arrivals
    }

    #[track_caller]
    fn panic_on_server_disconnect(&mut self) -> ! {
        if let Some(handle) = &self.server_thread {
            if handle.is_finished() {
                let handle = self.server_thread.take().unwrap();
                if let Err(panic) = handle.join() {
                    std::panic::resume_unwind(panic);
                }
                panic!("Server exited unexpectedly");
            }
        }

        panic!("Server dropped client receiver while still running");
    }

    pub(crate) fn cancel(&mut self, request_id: &RequestId) {
        let id_string = request_id.to_string();
        self.send_notification::<lsp_types::CancelNotification>(lsp_types::CancelParams {
            id: match id_string.parse() {
                Ok(id) => lsp_types::Id::Int(id),
                Err(_) => lsp_types::Id::String(id_string),
            },
        });
    }

    /// Handle workspace configuration requests from the server.
    ///
    /// Use the [`await_request`] method to wait for the server to send this request.
    ///
    /// [`await_request`]: TestServer::await_request
    #[track_caller]
    fn handle_workspace_configuration_request(
        &mut self,
        request_id: RequestId,
        params: &ConfigurationParams,
    ) {
        let mut results = Vec::new();

        for item in &params.items {
            let Some(scope_uri) = &item.scope_uri else {
                unimplemented!("Handling global configuration requests is not implemented yet");
            };
            let config_value = if let Some(options) = self.workspace_configurations.get(scope_uri) {
                // Return the configuration for the specific workspace
                //
                // As per the spec:
                //
                // > If the client can't provide a configuration setting for a given scope
                // > then null needs to be present in the returned array.
                match item.section.as_deref() {
                    Some("ty") => match serde_json::to_value(options) {
                        Ok(value) => value,
                        Err(err) => {
                            panic!("Failed to deserialize workspace configuration options: {err}")
                        }
                    },
                    Some(section) => {
                        tracing::debug!("Unrecognized section `{section}` for {scope_uri}");
                        serde_json::Value::Null
                    }
                    None => {
                        tracing::debug!(
                            "No section specified for workspace configuration of {scope_uri}",
                        );
                        serde_json::Value::Null
                    }
                }
            } else {
                tracing::debug!("No workspace configuration provided for {scope_uri}");
                serde_json::Value::Null
            };
            results.push(config_value);
        }

        let response = Response::new_ok(request_id, results);
        self.send(Message::Response(response));
    }

    /// Get the initialization result
    pub(crate) fn initialization_result(&self) -> Option<&InitializeResult> {
        self.initialize_response.as_ref()
    }

    pub(crate) fn file_uri(&self, path: impl AsRef<SystemPath>) -> Uri {
        Uri::from_file_path(self.file_path(path).as_std_path()).expect("Path must be a valid URI")
    }

    pub(crate) fn file_path(&self, path: impl AsRef<SystemPath>) -> SystemPathBuf {
        self.test_context.root().join(path)
    }

    pub(crate) fn write_file(
        &self,
        path: impl AsRef<SystemPath>,
        content: impl AsRef<str>,
    ) -> Result<()> {
        let file_path = self.file_path(path);
        // Ensure parent directories exists
        if let Some(parent) = file_path.parent() {
            fs::create_dir_all(parent.as_std_path())?;
        }
        fs::write(file_path.as_std_path(), content.as_ref())?;
        Ok(())
    }

    /// Send a `textDocument/didOpen` notification
    pub(crate) fn open_text_document(
        &mut self,
        path: impl AsRef<SystemPath>,
        content: impl AsRef<str>,
        version: i32,
    ) {
        self.open_text_document_as(path, content, version, LanguageKind::Python);
    }

    /// Send a `textDocument/didOpen` for a document in the given language.
    pub(crate) fn open_text_document_as(
        &mut self,
        path: impl AsRef<SystemPath>,
        content: impl AsRef<str>,
        version: i32,
        language_id: LanguageKind,
    ) {
        self.open_text_document_with_uri(self.file_uri(path), content, version, language_id);
    }

    /// Send a `textDocument/didOpen` notification for an unsaved virtual document.
    pub(crate) fn open_virtual_text_document(
        &mut self,
        path: impl AsRef<SystemVirtualPath>,
        content: impl AsRef<str>,
        version: i32,
    ) -> Result<()> {
        let uri = Uri::parse(path.as_ref().as_str())?;
        self.open_text_document_with_uri(uri, content, version, LanguageKind::Python);
        Ok(())
    }

    fn open_text_document_with_uri(
        &mut self,
        uri: Uri,
        content: impl AsRef<str>,
        version: i32,
        language_id: LanguageKind,
    ) {
        let params = DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri,
                language_id,
                version,
                text: content.as_ref().to_string(),
            },
        };
        self.send_notification::<DidOpenTextDocumentNotification>(params);
    }

    /// Send a `textDocument/didChange` notification with the given content changes
    pub(crate) fn change_text_document(
        &mut self,
        path: impl AsRef<SystemPath>,
        changes: Vec<TextDocumentContentChangeEvent>,
        version: i32,
    ) {
        let params = DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                text_document_identifier: TextDocumentIdentifier {
                    uri: self.file_uri(path),
                },
                version,
            },
            content_changes: changes,
        };
        self.send_notification::<DidChangeTextDocumentNotification>(params);
    }

    /// Send a `textDocument/didSave` notification
    pub(crate) fn save_text_document(&mut self, path: impl AsRef<SystemPath>) {
        let params = DidSaveTextDocumentParams {
            text_document: TextDocumentIdentifier {
                uri: self.file_uri(path),
            },
            text: None,
        };
        self.send_notification::<DidSaveTextDocumentNotification>(params);
    }

    /// Send a `textDocument/didClose` notification
    pub(crate) fn close_text_document(&mut self, path: impl AsRef<SystemPath>) {
        let params = DidCloseTextDocumentParams {
            text_document: TextDocumentIdentifier {
                uri: self.file_uri(path),
            },
        };
        self.send_notification::<DidCloseTextDocumentNotification>(params);
    }

    /// Send a `workspace/didChangeWatchedFiles` notification with the given file events
    pub(crate) fn did_change_watched_files(&mut self, events: Vec<FileEvent>) {
        let params = DidChangeWatchedFilesParams { changes: events };
        self.send_notification::<DidChangeWatchedFilesNotification>(params);
    }

    /// Sends a `workspace/didChangeWatchedFiles` notification for one path.
    pub(crate) fn did_change_watched_file(
        &mut self,
        path: impl AsRef<SystemPath>,
        kind: FileChangeType,
    ) {
        self.did_change_watched_files(vec![FileEvent {
            uri: self.file_uri(path),
            kind,
        }]);
    }

    /// Send a `workspace/didChangeWorkspaceFolders` notification with the given added/removed
    /// workspace folders. The paths provided should be paths to the root of the workspace folder.
    pub(crate) fn change_workspace_folders<P: AsRef<SystemPath>>(
        &mut self,
        added: impl IntoIterator<Item = P>,
        removed: impl IntoIterator<Item = P>,
    ) {
        let path_to_workspace_folder = |path: &SystemPath| -> WorkspaceFolder {
            let uri = self.file_uri(path);
            WorkspaceFolder {
                uri,
                name: path.file_name().unwrap_or("").to_string(),
            }
        };
        let params = DidChangeWorkspaceFoldersParams {
            event: WorkspaceFoldersChangeEvent {
                added: added
                    .into_iter()
                    .map(|path| path_to_workspace_folder(path.as_ref()))
                    .collect(),
                removed: removed
                    .into_iter()
                    .map(|path| path_to_workspace_folder(path.as_ref()))
                    .collect(),
            },
        };
        self.send_notification::<DidChangeWorkspaceFoldersNotification>(params);
    }

    pub(crate) fn rename(
        &mut self,
        document: &Uri,
        position: lsp_types::Position,
        new_name: &str,
    ) -> Result<Option<WorkspaceEdit>, ()> {
        if self
            .send_request_await::<PrepareRenameRequest>(lsp_types::PrepareRenameParams {
                text_document_position_params: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier {
                        uri: document.clone(),
                    },
                    position,
                },
                work_done_progress_params: WorkDoneProgressParams::default(),
            })
            .is_none()
        {
            return Err(());
        }

        Ok(
            self.send_request_await::<lsp_types::RenameRequest>(lsp_types::RenameParams {
                text_document_position_params: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier {
                        uri: document.clone(),
                    },
                    position,
                },
                new_name: new_name.to_string(),
                work_done_progress_params: WorkDoneProgressParams::default(),
            }),
        )
    }

    pub(crate) fn will_rename_files(&mut self, files: Vec<FileRename>) -> Option<WorkspaceEdit> {
        self.send_request_await::<WillRenameFilesRequest>(lsp_types::RenameFilesParams { files })
    }

    /// Send a `textDocument/diagnostic` request for the document at the given path.
    ///
    /// sent again when the server cancels it to take in a change, as
    /// [`Self::workspace_diagnostic_request`] is
    #[track_caller]
    pub(crate) fn document_diagnostic_request(
        &mut self,
        path: impl AsRef<SystemPath>,
        previous_result_id: Option<String>,
    ) -> DocumentDiagnosticReport {
        self.document_diagnostic_request_at(self.file_uri(path), previous_result_id)
    }

    /// Send a `textDocument/diagnostic` request for the document at `uri`, which has no path
    /// where it was never saved.
    pub(crate) fn document_diagnostic_request_at(
        &mut self,
        uri: Uri,
        previous_result_id: Option<String>,
    ) -> DocumentDiagnosticReport {
        let params = DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier { uri },
            identifier: Some("ty".to_string()),
            previous_result_id,
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        };

        loop {
            let id = self.send_request::<DocumentDiagnosticRequest>(params.clone());
            match self.try_await_response::<DocumentDiagnosticRequest>(&id, None) {
                Ok(report) => return report,
                Err(AwaitResponseError::RequestFailed(error)) if asks_to_retrigger(&error) => {
                    tracing::debug!("Retriggering document diagnostic request {id}");
                }
                Err(error) => panic!("Failed to receive response for request {id}: {error}"),
            }
        }
    }

    /// Send a `workspace/diagnostic` request with optional previous result IDs.
    ///
    /// a change the server takes in while it checks the workspace cancels the check, and the
    /// server answers `ServerCancelled` with `retriggerRequest: true`, which is it asking the
    /// client to send the request again. this does, as a client does. a test that watches the
    /// file system meets it whenever a pull overlaps a change the watcher reports, one the test
    /// made or one the operating system reports late for a file the test wrote before the server
    /// started
    #[track_caller]
    pub(crate) fn workspace_diagnostic_request(
        &mut self,
        work_done_token: Option<lsp_types::ProgressToken>,
        previous_result_ids: Option<Vec<PreviousResultId>>,
    ) -> WorkspaceDiagnosticReport {
        let params = WorkspaceDiagnosticParams {
            identifier: Some("ty".to_string()),
            previous_result_ids: previous_result_ids.unwrap_or_default(),
            work_done_progress_params: WorkDoneProgressParams { work_done_token },
            partial_result_params: PartialResultParams::default(),
        };

        loop {
            let id = self.send_request::<WorkspaceDiagnosticRequest>(params.clone());
            match self.try_await_response::<WorkspaceDiagnosticRequest>(&id, None) {
                Ok(report) => return report,
                Err(AwaitResponseError::RequestFailed(error)) if asks_to_retrigger(&error) => {
                    tracing::debug!("Retriggering workspace diagnostic request {id}");
                }
                Err(error) => panic!("Failed to receive response for request {id}: {error}"),
            }
        }
    }

    /// Send a `textDocument/definition` request for the document at the given path and position.
    pub(crate) fn goto_definition_request(
        &mut self,
        path: impl AsRef<SystemPath>,
        position: Position,
    ) -> Option<DefinitionResponse> {
        let params = DefinitionParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: self.file_uri(path),
                },
                position,
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        };
        let id = self.send_request::<DefinitionRequest>(params);
        self.await_response::<DefinitionRequest>(&id)
    }

    /// Send a `textDocument/hover` request for the document at the given path and position.
    pub(crate) fn hover_request(
        &mut self,
        path: impl AsRef<SystemPath>,
        position: Position,
    ) -> Option<Hover> {
        let params = HoverParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: self.file_uri(path),
                },
                position,
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
        };
        let id = self.send_request::<HoverRequest>(params);
        self.await_response::<HoverRequest>(&id)
    }

    /// Sends a `textDocument/inlayHint` request for the document at the given path and range.
    pub(crate) fn inlay_hints_request(
        &mut self,
        path: impl AsRef<SystemPath>,
        range: Range,
    ) -> Option<Vec<InlayHint>> {
        let params = InlayHintParams {
            text_document: TextDocumentIdentifier {
                uri: self.file_uri(path),
            },
            range,
            work_done_progress_params: WorkDoneProgressParams::default(),
        };
        let id = self.send_request::<InlayHintRequest>(params);
        self.await_response::<InlayHintRequest>(&id)
    }

    /// Sends a `textDocument/completion` request for the document at the given URI and position.
    pub(crate) fn completion_request(
        &mut self,
        uri: &Uri,
        position: Position,
    ) -> Vec<CompletionItem> {
        let completions_id = self.send_request::<CompletionRequest>(CompletionParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position,
            },
            work_done_progress_params: lsp_types::WorkDoneProgressParams::default(),
            partial_result_params: lsp_types::PartialResultParams::default(),
            context: Some(lsp_types::CompletionContext {
                trigger_kind: CompletionTriggerKind::TriggerForIncompleteCompletions,
                trigger_character: None,
            }),
        });
        match self.await_response::<lsp_types::CompletionRequest>(&completions_id) {
            Some(CompletionResponse::CompletionItemList(array)) => array,
            Some(CompletionResponse::CompletionList(lsp_types::CompletionList {
                items, ..
            })) => items,
            None => vec![],
        }
    }

    /// Sends a `textDocument/signatureHelp` request for the document at the given URI and position.
    pub(crate) fn signature_help_request(
        &mut self,
        uri: &Uri,
        position: Position,
    ) -> Option<SignatureHelp> {
        let signature_help_id = self.send_request::<SignatureHelpRequest>(SignatureHelpParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position,
            },
            work_done_progress_params: lsp_types::WorkDoneProgressParams::default(),
            context: Some(lsp_types::SignatureHelpContext {
                trigger_kind: SignatureHelpTriggerKind::Invoked,
                trigger_character: None,
                is_retrigger: false,
                active_signature_help: None,
            }),
        });
        self.await_response::<SignatureHelpRequest>(&signature_help_id)
    }

    pub(crate) fn semantic_tokens_full_request(&mut self, uri: &Uri) -> Option<SemanticTokens> {
        self.send_request_await::<lsp_types::SemanticTokensRequest>(
            lsp_types::SemanticTokensParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                work_done_progress_params: lsp_types::WorkDoneProgressParams::default(),
                partial_result_params: PartialResultParams::default(),
            },
        )
    }

    /// Sends a `textDocument/documentSymbol` request for the document at the given URI.
    pub(crate) fn document_symbol_request(&mut self, uri: &Uri) -> Option<DocumentSymbolResponse> {
        self.send_request_await::<lsp_types::DocumentSymbolRequest>(DocumentSymbolParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        })
    }

    pub(crate) fn folding_range_request(&mut self, uri: &Uri) -> Option<Vec<FoldingRange>> {
        self.send_request_await::<lsp_types::FoldingRangeRequest>(FoldingRangeParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        })
    }

    pub(crate) fn document_highlights_request(
        &mut self,
        uri: &Uri,
        position: Position,
    ) -> Option<Vec<lsp_types::DocumentHighlight>> {
        self.send_request_await::<lsp_types::DocumentHighlightRequest>(
            lsp_types::DocumentHighlightParams {
                text_document_position_params: lsp_types::TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position,
                },
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: PartialResultParams::default(),
            },
        )
    }

    pub(crate) fn document_symbols_request(
        &mut self,
        uri: &Uri,
    ) -> Option<lsp_types::DocumentSymbolResponse> {
        self.send_request_await::<lsp_types::DocumentSymbolRequest>(
            lsp_types::DocumentSymbolParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: PartialResultParams::default(),
            },
        )
    }

    /// Adds a workspace folder configuration to this wrapper's state.
    ///
    /// This is meant to roughly model VS Code's "Add Folder to Workspace"
    /// functionality.
    ///
    /// This doesn't actually correspond to any communication with an LSP
    /// server. To do that, you'll want `change_workspace_folders`.
    ///
    /// # Errors
    ///
    /// This can return an error when there is a problem converting the
    /// given workspace folder root path to a URI.
    pub(crate) fn add_workspace_folder(
        &mut self,
        path: &SystemPath,
        options: Option<ClientOptions>,
    ) -> Result<()> {
        let path = self.test_context.root().join(path);
        let uri = Uri::from_file_path(path.as_std_path())
            .map_err(|()| anyhow!("Failed to convert workspace path to URI: {path}"))?;
        self.workspace_configurations
            .insert(uri, options.unwrap_or_default());
        Ok(())
    }
}

impl fmt::Debug for TestServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestServer")
            .field("temp_dir", &self.test_context.root())
            .field("request_counter", &self.request_counter)
            .field("responses", &self.responses)
            .field("notifications", &self.notifications)
            .field("server_requests", &self.requests)
            .field("initialize_response", &self.initialize_response)
            .field("workspace_configurations", &self.workspace_configurations)
            .finish_non_exhaustive()
    }
}

impl TestServer {
    /// a builder for another server on this server's files, for what one server leaves the next:
    /// drop this server before building it
    pub(crate) fn later_server(&self) -> TestServerBuilder {
        TestServerBuilder::on(Rc::clone(&self.test_context))
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        // If initialization panicked, there is no running session to shut down. Trying to send
        // another request could panic again while the test is already unwinding.
        if self.initialize_response.is_none() {
            return;
        }

        self.drain_messages();

        // Follow the LSP protocol to shutdown the server gracefully.
        //
        // The `server_thread` could be `None` if the server exited unexpectedly or panicked or if
        // it dropped the client connection.
        let shutdown_error = if self.server_thread.is_some() && !self.shutdown_requested {
            let shutdown_id = self.send_request::<ShutdownRequest>(());
            match self.try_await_response::<ShutdownRequest>(&shutdown_id, None) {
                Ok(()) => {
                    self.send_notification::<ExitNotification>(());

                    None
                }
                Err(err) => Some(format!("Failed to get shutdown response: {err:?}")),
            }
        } else {
            None
        };

        // Drop the client connection before joining the server thread to avoid any hangs
        // in case the server didn't respond to the shutdown request.
        if let Some(client_connection) = self.client_connection.take() {
            if !std::thread::panicking() {
                // Wait for the client sender to drop (confirmation that it processed the exit notification).

                match client_connection
                    .receiver
                    .recv_timeout(Duration::from_secs(20))
                {
                    Err(RecvTimeoutError::Disconnected) => {
                        // Good, the server terminated
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        tracing::warn!(
                            "The server didn't exit within 20ms after receiving the EXIT notification"
                        );
                    }
                    Ok(message) => {
                        self.handle_message(message);
                    }
                }
            }
        }

        if std::thread::panicking() {
            // If the test server panicked, avoid further assertions.
            return;
        }

        if let Some(server_thread) = self.server_thread.take() {
            if let Err(err) = server_thread.join() {
                panic!("Panic in the server thread: {err:?}");
            }
        }

        if let Some(error) = shutdown_error {
            panic!("Test server did not shut down gracefully: {error}");
        }

        self.assert_no_pending_messages();
    }
}

/// Builder for creating test servers with specific configurations
pub(crate) struct TestServerBuilder {
    test_context: Rc<TestContext>,
    workspaces: Vec<(WorkspaceFolder, Option<ClientOptions>)>,
    initialization_options: Option<Value>,
    client_capabilities: ClientCapabilities,
    env_vars: Vec<(String, Option<String>)>,
    project_server_directory: Option<SystemPathBuf>,
    watch_file_system: bool,
    by: ByProgram,
    current_directory: Option<SystemPathBuf>,
    held_commands: Option<crossbeam::channel::Receiver<()>>,
    /// whether the server lints, which the tests of everything else would report on otherwise
    lint: bool,
    /// the server's worker threads: one, unless a test of work running side by side asks for more
    worker_threads: NonZeroUsize,
}

impl TestServerBuilder {
    /// Create a new builder
    pub(crate) fn new() -> Result<Self> {
        Ok(Self::on(Rc::new(TestContext::new()?)))
    }

    /// a builder for a server on the files `test_context` holds
    fn on(test_context: Rc<TestContext>) -> Self {
        // Default client capabilities for the test server:
        //
        // These are common capabilities that all clients support:
        // - Supports publishing diagnostics
        //
        // These are enabled by default for convenience but can be disabled using the builder
        // methods:
        // - Supports pulling workspace configuration
        // - Support for pull diagnostics
        let client_capabilities = ClientCapabilities {
            text_document: Some(TextDocumentClientCapabilities {
                publish_diagnostics: Some(PublishDiagnosticsClientCapabilities::default()),
                diagnostic: Some(DiagnosticClientCapabilities::default()),
                ..TextDocumentClientCapabilities::default()
            }),
            workspace: Some(WorkspaceClientCapabilities {
                configuration: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };

        Self {
            workspaces: Vec::new(),
            test_context,
            initialization_options: None,
            client_capabilities,
            env_vars: Vec::new(),
            project_server_directory: None,
            watch_file_system: false,
            by: ByProgram::default(),
            current_directory: None,
            held_commands: None,
            lint: false,
            worker_threads: NonZeroUsize::MIN,
        }
    }

    /// Set the initial client options for the test server.
    pub(crate) fn with_initialization_options(self, options: &ClientOptions) -> Self {
        self.with_raw_initialization_options(json!(options))
    }

    /// Set raw initialization JSON for malformed or startup-only settings.
    pub(crate) fn with_raw_initialization_options(mut self, options: Value) -> Self {
        self.initialization_options = Some(options);
        self
    }

    /// Use the uv executable on the test process's PATH.
    #[cfg(feature = "test-uv")]
    pub(crate) fn with_real_uv(mut self) -> Result<Self> {
        let uv = OsSystem::default().which("uv")?;
        self.env_vars
            .extend(uv_test_env_vars().map(|(name, value)| (name.to_owned(), Some(value))));
        Ok(self.with_env_var("UV", uv.as_str()))
    }

    /// Select uv as the script project manager in the editor configuration.
    pub(crate) fn with_uv_script_manager(mut self) -> Self {
        let options = self.initialization_options.get_or_insert_with(|| json!({}));
        options["configuration"]["project-manager"]["script"] = json!("uv");
        self
    }

    /// Set the legacy `experimental.useUv` editor option.
    pub(crate) fn with_use_uv(mut self, use_uv: UseUv) -> Self {
        self.initialization_options.get_or_insert_with(|| json!({}))["experimental"]["useUv"] =
            json!(use_uv);
        self
    }

    /// hold back every command the server runs, `uv` included, until the returned
    /// [`CommandRelease`] is dropped, and then run each as it would have run
    pub(crate) fn hold_commands(mut self) -> (Self, CommandRelease) {
        let (release, released) = crossbeam::channel::bounded(0);
        self.held_commands = Some(released);
        (self, CommandRelease { _release: release })
    }

    /// Set an environment variable for the test server's system.
    pub(crate) fn with_env_var(
        mut self,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        self.env_vars.push((name.into(), Some(value.into())));
        self
    }

    /// Add a workspace to the test server with the given root path and options.
    /// An existing file can also be used to model clients that send file-valued workspace roots.
    ///
    /// This option will be used to respond to the `workspace/configuration` request that the
    /// server will send to the client.
    ///
    /// If `options` is `None`, the test server will respond with `null` for this workspace
    /// when the server sends a `workspace/configuration` request.
    pub(crate) fn with_workspace(
        mut self,
        workspace_root: &SystemPath,
        options: Option<ClientOptions>,
    ) -> Result<Self> {
        let workspace_path = self.test_context.root().join(workspace_root);
        if !workspace_path.as_std_path().is_file() {
            fs::create_dir_all(workspace_path.as_std_path())?;
        }

        self.workspaces.push((
            WorkspaceFolder {
                uri: Uri::from_file_path(workspace_path.as_std_path()).map_err(|()| {
                    anyhow!("Failed to convert workspace path to URI: {workspace_path}")
                })?,
                name: workspace_root.file_name().unwrap_or("test").to_string(),
            },
            options,
        ));

        Ok(self)
    }

    /// Enable or disable pull diagnostics capability
    pub(crate) fn enable_pull_diagnostics(mut self, enabled: bool) -> Self {
        self.client_capabilities
            .text_document
            .get_or_insert_default()
            .diagnostic = if enabled {
            Some(DiagnosticClientCapabilities::default())
        } else {
            None
        };
        self
    }

    /// Enable or disable hierarchical document symbol responses.
    pub(crate) fn enable_hierarchical_document_symbols(mut self, enabled: bool) -> Self {
        self.client_capabilities
            .text_document
            .get_or_insert_default()
            .document_symbol
            .get_or_insert_default()
            .hierarchical_document_symbol_support = Some(enabled);
        self
    }

    /// Enable server-requested refreshes for pull diagnostics.
    pub(crate) fn enable_workspace_diagnostic_refresh(mut self, enabled: bool) -> Self {
        self.client_capabilities
            .workspace
            .get_or_insert_default()
            .diagnostics
            .get_or_insert_default()
            .refresh_support = Some(enabled);
        self
    }

    /// Enable server-created work-done progress.
    #[cfg(feature = "test-uv")]
    pub(crate) fn enable_work_done_progress(mut self, enabled: bool) -> Self {
        self.client_capabilities
            .window
            .get_or_insert_default()
            .work_done_progress = Some(enabled);
        self
    }

    /// Enable or disable dynamic registration of diagnostics capability
    pub(crate) fn enable_diagnostic_dynamic_registration(mut self, enabled: bool) -> Self {
        self.client_capabilities
            .text_document
            .get_or_insert_default()
            .diagnostic
            .get_or_insert_default()
            .dynamic_registration = Some(enabled);
        self
    }

    /// Enable or disable workspace configuration capability
    pub(crate) fn enable_workspace_configuration(mut self, enabled: bool) -> Self {
        self.client_capabilities
            .workspace
            .get_or_insert_default()
            .configuration = Some(enabled);
        self
    }

    /// Enable or disable inlay hints capability
    pub(crate) fn enable_inlay_hints(mut self, enabled: bool) -> Self {
        self.client_capabilities
            .text_document
            .get_or_insert_default()
            .inlay_hint = if enabled {
            Some(InlayHintClientCapabilities::default())
        } else {
            None
        };
        self
    }

    /// Enable server-requested refreshes for inlay hints.
    pub(crate) fn enable_inlay_hint_refresh(mut self, enabled: bool) -> Self {
        self.client_capabilities
            .workspace
            .get_or_insert_default()
            .inlay_hint
            .get_or_insert_default()
            .refresh_support = Some(enabled);
        self
    }

    /// Enable server-requested refreshes for code lenses.
    pub(crate) fn enable_code_lens_refresh(mut self, enabled: bool) -> Self {
        self.client_capabilities
            .workspace
            .get_or_insert_default()
            .code_lens
            .get_or_insert_default()
            .refresh_support = Some(enabled);
        self
    }

    /// Enable or disable the completion snippet capability.
    /// set what the client says of completions, in place of anything said before
    pub(crate) fn with_completion_capabilities(
        mut self,
        completion: lsp_types::CompletionClientCapabilities,
    ) -> Self {
        self.client_capabilities
            .text_document
            .get_or_insert_default()
            .completion = Some(completion);
        self
    }

    pub(crate) fn enable_completion_snippets(mut self, enabled: bool) -> Self {
        self.client_capabilities
            .text_document
            .get_or_insert_default()
            .completion
            .get_or_insert_default()
            .completion_item
            .get_or_insert_default()
            .snippet_support = Some(enabled);
        self
    }

    /// Let the client resolve a code action's edit with `codeAction/resolve`.
    pub(crate) fn enable_code_action_edit_resolve(mut self) -> Self {
        self.client_capabilities
            .text_document
            .get_or_insert_default()
            .code_action
            .get_or_insert_default()
            .resolve_support = Some(lsp_types::ClientCodeActionResolveOptions {
            properties: vec!["edit".to_string()],
        });
        self
    }

    /// take workspace edits as ordered `documentChanges` with change annotations, and file
    /// renames among them
    pub(crate) fn enable_annotated_workspace_edits(mut self) -> Self {
        let workspace_edit = self
            .client_capabilities
            .workspace
            .get_or_insert_default()
            .workspace_edit
            .get_or_insert_default();
        workspace_edit.document_changes = Some(true);
        workspace_edit.resource_operations = Some(vec![lsp_types::ResourceOperationKind::Rename]);
        workspace_edit.change_annotation_support =
            Some(lsp_types::ChangeAnnotationsSupportOptions {
                groups_on_label: Some(true),
            });
        self
    }

    /// Enable dynamic file watching, optionally with relative patterns.
    pub(crate) fn with_watched_file_support(mut self, relative_pattern_support: bool) -> Self {
        self.client_capabilities
            .workspace
            .get_or_insert_default()
            .did_change_watched_files = Some(DidChangeWatchedFilesClientCapabilities {
            dynamic_registration: Some(true),
            relative_pattern_support: Some(relative_pattern_support),
        });
        self
    }

    pub(crate) fn enable_diagnostic_related_information(mut self, enabled: bool) -> Self {
        self.client_capabilities
            .text_document
            .get_or_insert_default()
            .publish_diagnostics
            .get_or_insert_default()
            .diagnostics_capabilities
            .related_information = Some(enabled);
        self
    }

    pub(crate) fn enable_multiline_token_support(mut self, enabled: bool) -> Self {
        self.client_capabilities
            .text_document
            .get_or_insert_default()
            .semantic_tokens
            .get_or_insert_default()
            .multiline_token_support = Some(enabled);
        self
    }

    /// set what the client says it does with folding ranges: whether it folds whole lines only,
    /// whether it shows `collapsedText`, and the folding range kinds it lists as supported
    pub(crate) fn with_folding_range_capabilities(
        mut self,
        line_folding_only: bool,
        collapsed_text: bool,
        kinds: &[&'static str],
    ) -> Self {
        self.client_capabilities
            .text_document
            .get_or_insert_default()
            .folding_range = Some(lsp_types::FoldingRangeClientCapabilities {
            line_folding_only: Some(line_folding_only),
            folding_range: Some(lsp_types::ClientFoldingRangeOptions::new(Some(
                collapsed_text,
            ))),
            folding_range_kind: Some(lsp_types::ClientFoldingRangeKindOptions::new(Some(
                kinds
                    .iter()
                    .map(|kind| match *kind {
                        "comment" => lsp_types::FoldingRangeKind::Comment,
                        "imports" => lsp_types::FoldingRangeKind::Imports,
                        "region" => lsp_types::FoldingRangeKind::Region,
                        custom => lsp_types::FoldingRangeKind::Custom(custom.into()),
                    })
                    .collect(),
            ))),
            ..Default::default()
        });
        self
    }

    /// Set the hover content format preference for the client
    pub(crate) fn with_hover_content_format(mut self, formats: Vec<lsp_types::MarkupKind>) -> Self {
        self.client_capabilities
            .text_document
            .get_or_insert_default()
            .hover
            .get_or_insert_default()
            .content_format = Some(formats);
        self
    }

    /// Set the completion documentation format preference for the client
    pub(crate) fn with_completion_documentation_format(
        mut self,
        formats: Vec<lsp_types::MarkupKind>,
    ) -> Self {
        self.client_capabilities
            .text_document
            .get_or_insert_default()
            .completion
            .get_or_insert_default()
            .completion_item
            .get_or_insert_default()
            .documentation_format = Some(formats);
        self
    }

    /// Advertise support for ty's fully rendered diagnostic output.
    pub(crate) fn with_full_diagnostic_output(mut self) -> Self {
        let experimental = self
            .client_capabilities
            .experimental
            .get_or_insert_with(|| serde_json::json!({}));
        experimental
            .as_object_mut()
            .expect("experimental capabilities must be a JSON object")
            .insert("fullDiagnosticOutput".to_string(), serde_json::json!(true));
        self
    }

    /// ask, with `experimental.diagnosticMarkdown`, for the message of a diagnostic that quotes a
    /// piece of code as markdown too
    pub(crate) fn with_diagnostic_markdown(mut self) -> Self {
        let experimental = self
            .client_capabilities
            .experimental
            .get_or_insert_with(|| serde_json::json!({}));
        experimental
            .as_object_mut()
            .expect("experimental capabilities must be a JSON object")
            .insert("diagnosticMarkdown".to_string(), serde_json::json!(true));
        self
    }

    /// ask, with `experimental.unreachableWithoutSemanticTokens`, for no semantic token inside
    /// code reported as unreachable
    pub(crate) fn with_unreachable_without_semantic_tokens(mut self) -> Self {
        let experimental = self
            .client_capabilities
            .experimental
            .get_or_insert_with(|| serde_json::json!({}));
        experimental
            .as_object_mut()
            .expect("experimental capabilities must be a JSON object")
            .insert(
                "unreachableWithoutSemanticTokens".to_string(),
                serde_json::json!(true),
            );
        self
    }

    /// ask, with `experimental.unreachableSemanticTokenModifier`, for every semantic token inside
    /// code reported as unreachable to carry the `unreachable` modifier
    pub(crate) fn with_unreachable_semantic_token_modifier(mut self) -> Self {
        let experimental = self
            .client_capabilities
            .experimental
            .get_or_insert_with(|| serde_json::json!({}));
        experimental
            .as_object_mut()
            .expect("experimental capabilities must be a JSON object")
            .insert(
                "unreachableSemanticTokenModifier".to_string(),
                serde_json::json!(true),
            );
        self
    }

    /// Advertise support for the `ty.triggerParameterHints` completion command.
    pub(crate) fn with_trigger_parameter_hints_command(mut self) -> Self {
        let experimental = self
            .client_capabilities
            .experimental
            .get_or_insert_with(|| serde_json::json!({}));
        experimental
            .as_object_mut()
            .expect("experimental capabilities must be a JSON object")
            .insert(
                "commands".to_string(),
                serde_json::json!({ "commands": ["ty.triggerParameterHints"] }),
            );
        self
    }

    /// Enable or disable location link support for goto implementations
    pub(crate) fn enable_implementations_link_support(mut self, enabled: bool) -> Self {
        self.client_capabilities
            .text_document
            .get_or_insert_default()
            .implementation
            .get_or_insert_default()
            .link_support = Some(enabled);
        self
    }

    /// Set custom client capabilities (overrides any previously set capabilities)
    #[expect(dead_code)]
    pub(crate) fn with_client_capabilities(mut self, capabilities: ClientCapabilities) -> Self {
        self.client_capabilities = capabilities;
        self
    }

    pub(crate) fn file_path(&self, path: impl AsRef<SystemPath>) -> SystemPathBuf {
        self.test_context.root().join(path)
    }

    pub(crate) fn file_uri(&self, path: impl AsRef<SystemPath>) -> Uri {
        Uri::from_file_path(self.file_path(path).as_std_path()).expect("Path must be a valid URI")
    }

    /// Write a file to the test directory
    pub(crate) fn with_file(
        self,
        path: impl AsRef<SystemPath>,
        content: impl AsRef<str>,
    ) -> Result<Self> {
        let file_path = self.file_path(path);
        // Ensure parent directories exists
        if let Some(parent) = file_path.parent() {
            fs::create_dir_all(parent.as_std_path())?;
        }
        fs::write(file_path.as_std_path(), content.as_ref())?;
        Ok(self)
    }

    /// Put the executable `script`, a file of `tests/e2e/scripts`, at `path` in the test directory.
    ///
    /// The first run of an executable that was just written can be held before it starts while the
    /// operating system assesses the file. macOS does this, for a second on an idle machine and for
    /// most of a minute on a busy one. So `path` is a symbolic link to the one committed script,
    /// which is assessed once rather than once per test, and the script is run here for as long as
    /// that takes, before anything waits for the server to run it. A script finds what the test
    /// writes beside it through `$0`, which is the path of the link.
    #[cfg(unix)]
    pub(crate) fn with_script(self, path: impl AsRef<SystemPath>, script: &str) -> Result<Self> {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/e2e/scripts")
            .join(script);
        let link = self.file_path(path);
        if let Some(parent) = link.parent() {
            fs::create_dir_all(parent.as_std_path())?;
        }
        // as writing a file does, this replaces what a test put there before
        match fs::remove_file(link.as_std_path()) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        std::os::unix::fs::symlink(&source, link.as_std_path())?;
        let status = std::process::Command::new(link.as_std_path())
            .arg("--warm-up")
            .status()
            .with_context(|| format!("failed to run {}", source.display()))?;
        if !status.success() {
            return Err(anyhow!("{} did not run: {status}", source.display()));
        }
        Ok(self)
    }

    /// Write multiple files to the test directory
    pub(crate) fn with_files<P, C, I>(mut self, files: I) -> Result<Self>
    where
        I: IntoIterator<Item = (P, C)>,
        P: AsRef<SystemPath>,
        C: AsRef<str>,
    {
        for (path, content) in files {
            self = self.with_file(path, content)?;
        }
        Ok(self)
    }

    /// Let `by` command lines reach this server, announcing it in `directory`.
    ///
    /// Off by default, and never the user's own directory: a test server that published
    /// itself there would be found and asked for answers by whatever `by check` the person
    /// running the tests has going in another terminal.
    pub(crate) fn with_project_server(mut self, directory: &SystemPath) -> Self {
        self.project_server_directory = Some(directory.to_path_buf());
        self
    }

    /// Start the server watching the file system itself, as `by server` does.
    ///
    /// Off by default: a server that watches the test's directory is told about every file the
    /// test writes, and answers each with refresh requests that a test would then have to claim.
    pub(crate) fn watch_file_system(mut self) -> Self {
        self.watch_file_system = true;
        self
    }

    /// Start the server as a `by` whose command line `command_line` describes, which `by server`
    /// describes from its own parser.
    pub(crate) fn with_command_line(mut self, command_line: CommandLine) -> Self {
        self.by.command_line = command_line;
        self
    }

    /// start the server as `by ty server` does, which checks types as ty would
    pub(crate) fn running_as_ty(mut self) -> Self {
        self.by.configuration = ConfigurationNames::Ty;
        self
    }

    /// Start the server as the `by` at `executable`, which it runs a project's program through.
    #[cfg(unix)]
    pub(crate) fn with_by_executable(mut self, executable: &SystemPath) -> Self {
        self.by.executable = Some(executable.as_std_path().to_path_buf());
        self
    }

    /// run the server's background work on `threads` worker threads
    pub(crate) fn with_worker_threads(mut self, threads: NonZeroUsize) -> Self {
        self.worker_threads = threads;
        self
    }

    /// keep the answers a later server gives in `directory`, below the test's directory, as a
    /// server keeps them in the user cache directory
    pub(crate) fn with_answer_directory(mut self, directory: &SystemPath) -> Self {
        self.by.answer_directory = Some(self.file_path(directory).into_std_path_buf());
        self
    }

    /// Start the server in `directory`, relative to the test's directory, rather than in the
    /// test's directory itself: the directory a server started without workspace folders takes
    /// as its workspace
    pub(crate) fn with_current_directory(mut self, directory: &SystemPath) -> Result<Self> {
        fs::create_dir_all(self.test_context.root().join(directory).as_std_path())?;
        self.current_directory = Some(directory.to_path_buf());
        Ok(self)
    }

    /// have the server lint, as it does unless a client turns it off
    pub(crate) fn with_lint(mut self) -> Self {
        self.lint = true;
        self
    }

    /// Build the test server
    pub(crate) fn build(mut self) -> TestServer {
        if !self.lint
            && let Some(options) = self
                .initialization_options
                .get_or_insert_with(|| json!({}))
                .as_object_mut()
        {
            // options that are not set are sent as `null`
            let lint = options.entry("lint").or_insert(Value::Null);
            if lint.is_null() {
                *lint = json!({ "enable": false });
            }
        }
        TestServer::new(
            self.workspaces,
            self.test_context,
            self.client_capabilities,
            self.initialization_options,
            self.env_vars,
            self.project_server_directory,
            self.watch_file_system,
            self.by,
            self.current_directory.as_deref(),
            self.held_commands,
            self.worker_threads,
        )
    }
}

/// lets the commands [`TestServerBuilder::hold_commands`] held back run, once dropped
pub(crate) struct CommandRelease {
    _release: crossbeam::channel::Sender<()>,
}

/// runs each command on `system` once the [`CommandRelease`] is dropped: nothing is ever sent, so
/// `recv` waits until the sender is gone
#[derive(Clone)]
struct HeldCommands {
    released: crossbeam::channel::Receiver<()>,
    system: OsSystem,
}

impl CommandExecutor for HeldCommands {
    fn execute(&self, command: Command) -> std::io::Result<std::process::Output> {
        self.released.recv().ok();
        self.system.execute(command)
    }

    fn dyn_clone(&self) -> Box<dyn CommandExecutor> {
        Box::new(self.clone())
    }
}

/// A context specific to a server test.
///
/// This creates a temporary directory that is used as the current working directory for the server
/// in which the test files are stored. This also holds the insta settings scope that filters out
/// the temporary directory path from snapshots.
///
/// This is similar to the `CliTest` in `ty` crate.
struct TestContext {
    _temp_dir: TempDir,
    _settings_scope: SettingsBindDropGuard,
    project_dir: SystemPathBuf,
}

impl TestContext {
    pub(crate) fn new() -> anyhow::Result<Self> {
        let temp_dir = TempDir::new()?;

        // Canonicalize the tempdir path because macos uses symlinks for tempdirs
        // and that doesn't play well with our snapshot filtering.
        // Simplify with dunce because otherwise we get UNC paths on Windows.
        let project_dir = SystemPathBuf::from_path_buf(
            dunce::simplified(
                &temp_dir
                    .path()
                    .canonicalize()
                    .context("Failed to canonicalize project path")?,
            )
            .to_path_buf(),
        )
        .map_err(|path| {
            anyhow!(
                "Failed to create test directory: `{}` contains non-Unicode characters",
                path.display()
            )
        })?;

        let mut settings = insta::Settings::clone_current();
        let project_dir_uri = Uri::from_file_path(project_dir.as_std_path())
            .map_err(|()| anyhow!("Failed to convert root directory to uri"))?;
        for (pattern, replacement) in snapshot_filters(project_dir.as_str(), project_dir_uri.path())
        {
            settings.add_filter(&pattern, replacement);
        }

        let settings_scope = settings.bind_to_scope();

        Ok(Self {
            project_dir,
            _temp_dir: temp_dir,
            _settings_scope: settings_scope,
        })
    }

    pub(crate) fn root(&self) -> &SystemPath {
        &self.project_dir
    }
}

fn tempdir_filter(path: impl AsRef<str>) -> String {
    format!(r"{}\\?/?", regex::escape(path.as_ref()))
}

/// What a snapshot has to have taken out of it to be the same everywhere, in the
/// order it is taken out.
///
/// The order carries meaning: a path inside a JSON snapshot has its separators
/// escaped, so on Windows nothing that matches `\` matches the `\\` the snapshot
/// holds. The escaping is undone part way through, and what the directory looks
/// like on either side of that is matched separately.
fn snapshot_filters(project_dir: &str, uri_path: &str) -> Vec<(String, &'static str)> {
    vec![
        // the directory as the system spells it, which on Windows is with `\`
        (tempdir_filter(project_dir), "<temp_dir>/"),
        // and as a `file:` URI spells it, which is with `/` and a leading one
        (tempdir_filter(uri_path), "<temp_dir>/"),
        // an escaped separator, which is what a JSON snapshot holds
        (r#"\\\\"#.to_string(), "/"),
        // the directory again, now that the line above has left it spelled with
        // `/`, which is also how an absolute glob spells it on every platform. On a
        // system that spells it that way already this is the first filter over
        // again, which matches nothing new
        (
            tempdir_filter(project_dir.replace('\\', "/")),
            "<temp_dir>/",
        ),
        (
            r#"The system cannot find the file specified."#.to_string(),
            "No such file or directory",
        ),
        (
            r"file://.*/stdlib/".to_string(),
            "file://<typeshed>/stdlib/",
        ),
    ]
}

/// A path a JSON snapshot holds is filtered whichever way the system spells it.
///
/// Windows spells it with `\`, which a JSON snapshot escapes, and a filter
/// written for the unescaped spelling silently misses — leaving a real path in
/// the snapshot, and a test that only fails there.
#[test]
fn a_path_in_a_json_snapshot_is_the_temp_directory_on_either_system() {
    let filtered = |directory: &str, uri_path: &str, snapshot: &str| {
        snapshot_filters(directory, uri_path).into_iter().fold(
            snapshot.to_string(),
            |snapshot, (pattern, replacement)| {
                regex::Regex::new(&pattern)
                    .expect("a filter to be a valid pattern")
                    .replace_all(&snapshot, replacement)
                    .into_owned()
            },
        )
    };

    assert_eq!(
        filtered(
            r"C:\Users\runner\AppData\Local\Temp\.tmp42",
            "/C:/Users/runner/AppData/Local/Temp/.tmp42",
            r#"{"root": "C:\\Users\\runner\\AppData\\Local\\Temp\\.tmp42\\src"}"#,
        ),
        r#"{"root": "<temp_dir>/src"}"#
    );

    assert_eq!(
        filtered(
            "/tmp/.tmp42",
            "/tmp/.tmp42",
            r#"{"root": "/tmp/.tmp42/src"}"#,
        ),
        r#"{"root": "<temp_dir>/src"}"#
    );
}
