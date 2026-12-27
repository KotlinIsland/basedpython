use crate::Db as _;
use crate::document::TextHash;
use crate::server::schedule::Task;
use crate::session::{DocumentRequestTarget, DocumentSnapshot, Session};
use anyhow::anyhow;
use lsp_server as server;
use lsp_server::{ErrorCode, RequestId};
use lsp_types::{LspNotificationMethod, Notification};
use lsp_types::{LspRequestMethod, Request};
use ruff_db::source::source_text;
use std::panic::{AssertUnwindSafe, UnwindSafe};
use ty_project::ProjectDatabase;

pub(super) mod changes;
mod diagnostics;
mod notifications;
mod program_files;
mod requests;
mod semantic_tokens;
mod symbols;
mod traits;
mod type_hierarchy;

use self::traits::{NotificationHandler, RequestHandler};
use super::{Result, schedule::BackgroundSchedule};
use crate::session::client::Client;
pub(in crate::server) use diagnostics::publish_document_diagnostics;
pub(crate) use diagnostics::{
    TranspileVerdicts, publish_all_document_diagnostics, publish_diagnostics_if_needed,
    publish_settings_diagnostics,
};
pub(crate) use requests::OPTIMIZE_IMPORTS;
pub(crate) use requests::SuspendedWorkspaceRequestKind;
pub(in crate::server) use requests::{
    answer_collect_tests, check_edited_test_items, warm_django_structure,
};
use ruff_db::panic::PanicError;

/// Processes a request from the client to the server.
///
/// The LSP specification requires that each request has exactly one response. Therefore,
/// it's crucial that all paths in this method call [`Client::respond`] exactly once.
/// The only exception to this is requests that were cancelled by the client. In this case,
/// the response was already sent by the [`notification::CancelNotificationHandler`].
pub(super) fn request(req: server::Request) -> Task {
    let id = req.id.clone();

    match LspRequestMethod::from(req.method.as_str()) {
        requests::ExecuteCommand::METHOD => sync_request_task::<requests::ExecuteCommand>(req),
        requests::CodeActionRequestHandler::METHOD => background_document_request_task::<
            requests::CodeActionRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::CodeActionResolveRequestHandler::METHOD => background_document_request_task::<
            requests::CodeActionResolveRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        requests::DocumentDiagnosticRequestHandler::METHOD => background_document_request_task::<
            requests::DocumentDiagnosticRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        requests::WorkspaceDiagnosticRequestHandler::METHOD => background_request_task::<
            requests::WorkspaceDiagnosticRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        requests::CheckWorkspaceRequestHandler::METHOD => background_request_task::<
            requests::CheckWorkspaceRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::GotoTypeDefinitionRequestHandler::METHOD => background_document_request_task::<
            requests::GotoTypeDefinitionRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        requests::GotoDeclarationRequestHandler::METHOD => background_document_request_task::<
            requests::GotoDeclarationRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        requests::GotoImplementationRequestHandler::METHOD => background_document_request_task::<
            requests::GotoImplementationRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        requests::GotoDefinitionRequestHandler::METHOD => background_document_request_task::<
            requests::GotoDefinitionRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::HoverRequestHandler::METHOD => background_document_request_task::<
            requests::HoverRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::ReferencesRequestHandler::METHOD => background_document_request_task::<
            requests::ReferencesRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::ClassifiedReferencesRequestHandler::METHOD => background_document_request_task::<
            requests::ClassifiedReferencesRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        requests::SmartCompletionRequestHandler::METHOD => {
            background_document_request_task::<requests::SmartCompletionRequestHandler>(
                req,
                BackgroundSchedule::LatencySensitive,
            )
        }
        requests::MroRequestHandler::METHOD => background_document_request_task::<
            requests::MroRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::DocumentInheritedMembersRequestHandler::METHOD => {
            background_document_request_task::<requests::DocumentInheritedMembersRequestHandler>(
                req,
                BackgroundSchedule::Worker,
            )
        }
        requests::DocumentHighlightRequestHandler::METHOD => background_document_request_task::<
            requests::DocumentHighlightRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        requests::InlayHintRequestHandler::METHOD => background_document_request_task::<
            requests::InlayHintRequestHandler,
        >(req, BackgroundSchedule::Worker),
        // Asked alongside the inlay hints of the same pass, and answered off the same
        // parse, so it belongs on the same schedule as them
        requests::AlignmentGroupsRequestHandler::METHOD => background_document_request_task::<
            requests::AlignmentGroupsRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        // Sent while a debuggee is stopped, and re-sent on every step, so it is
        // latency sensitive in the way completion is: the answer is stale the
        // moment the program moves
        requests::DataFlowRequestHandler::METHOD => background_document_request_task::<
            requests::DataFlowRequestHandler,
        >(
            req, BackgroundSchedule::LatencySensitive
        ),
        // Sent when a user presses reload on a running debug session, so it is
        // latency sensitive for the same reason: somebody is watching a spinner.
        // It reads the project db and writes nothing, which is what lets it run
        // on a worker at all
        requests::TranspileForBuildRequestHandler::METHOD => {
            background_request_task::<requests::TranspileForBuildRequestHandler>(
                req,
                BackgroundSchedule::LatencySensitive,
            )
        }
        // the sibling of `by/transpileForBuild` for a program run in place, sent on the same
        // press of reload
        requests::RetranspileRequestHandler::METHOD => background_request_task::<
            requests::RetranspileRequestHandler,
        >(
            req, BackgroundSchedule::LatencySensitive
        ),
        // A table lookup with no document behind it: a reader can ask about a code they typed
        // into a prompt, with no file open at all.
        requests::ExplainRuleHandler::METHOD => {
            background_request_task::<requests::ExplainRuleHandler>(req, BackgroundSchedule::Worker)
        }
        requests::RulesHandler::METHOD => {
            background_request_task::<requests::RulesHandler>(req, BackgroundSchedule::Worker)
        }
        requests::LintRulesHandler::METHOD => {
            background_request_task::<requests::LintRulesHandler>(req, BackgroundSchedule::Worker)
        }
        requests::LintersHandler::METHOD => {
            background_request_task::<requests::LintersHandler>(req, BackgroundSchedule::Worker)
        }
        requests::RuffOptionsHandler::METHOD => {
            background_request_task::<requests::RuffOptionsHandler>(req, BackgroundSchedule::Worker)
        }
        requests::FormatHandler::METHOD => background_document_request_task::<
            requests::FormatHandler,
        >(req, BackgroundSchedule::Fmt),
        requests::FormatRangeHandler::METHOD => background_document_request_task::<
            requests::FormatRangeHandler,
        >(req, BackgroundSchedule::Fmt),
        requests::FormatSettingsHandler::METHOD => background_document_request_task::<
            requests::FormatSettingsHandler,
        >(req, BackgroundSchedule::Worker),
        requests::FormatSampleHandler::METHOD => background_document_request_task::<
            requests::FormatSampleHandler,
        >(req, BackgroundSchedule::Worker),
        // what the options may hold, which no project changes
        requests::OptionsSchemaHandler::METHOD => background_request_task::<
            requests::OptionsSchemaHandler,
        >(req, BackgroundSchedule::Worker),
        // the kinds of inlay hint, each with an example drawn in a database of its own, with no
        // document behind it
        requests::InlayHintCatalogHandler::METHOD => background_request_task::<
            requests::InlayHintCatalogHandler,
        >(req, BackgroundSchedule::Worker),
        // what `by` takes on its command line, which no project changes
        requests::CommandLineHandler::METHOD => {
            sync_request_task::<requests::CommandLineHandler>(req)
        }
        // a question about the text a `by repl` console holds, with no document behind it
        requests::InputStatusHandler::METHOD => {
            background_request_task::<requests::InputStatusHandler>(req, BackgroundSchedule::Worker)
        }
        // The program model a run configuration is built from. Asked by URI rather than by open
        // document, because the module a configuration names is usually not open, and asked off
        // an editor's own schedule, so none of the three is latency sensitive.
        requests::EntryPointHandler::METHOD => {
            background_request_task::<requests::EntryPointHandler>(req, BackgroundSchedule::Worker)
        }
        requests::TestItemsHandler::METHOD => {
            background_request_task::<requests::TestItemsHandler>(req, BackgroundSchedule::Worker)
        }
        requests::TestCollectionOutputHandler::METHOD => background_request_task::<
            requests::TestCollectionOutputHandler,
        >(req, BackgroundSchedule::Worker),
        // asked for on the main loop, and answered once the collections it asks for have
        // finished, see `requests::collect_tests`
        requests::CollectTestsHandler::METHOD => cast_request::<requests::CollectTestsHandler>(req)
            .map(|(id, params)| {
                Task::sync(move |session, client| {
                    requests::start_collect_tests(session, client, id, params);
                })
            }),
        requests::RunModulesHandler::METHOD => {
            background_request_task::<requests::RunModulesHandler>(req, BackgroundSchedule::Worker)
        }
        // every route the project serves, which an endpoints view lists off its own schedule
        requests::EndpointsHandler::METHOD => {
            background_request_task::<requests::EndpointsHandler>(req, BackgroundSchedule::Worker)
        }
        // the django projects and what django makes of them, for a structure view
        requests::DjangoStructureHandler::METHOD => background_request_task::<
            requests::DjangoStructureHandler,
        >(req, BackgroundSchedule::Worker),
        // the project's api lockfile, which is generated from every module rather than read
        requests::ApiLockHandler::METHOD => {
            background_request_task::<requests::ApiLockHandler>(req, BackgroundSchedule::Worker)
        }
        // git's merges of the project, which `by init --git-merge` sets up from the command line
        requests::GitMergeIntegrationHandler::METHOD => background_request_task::<
            requests::GitMergeIntegrationHandler,
        >(req, BackgroundSchedule::Worker),
        // a merge's and a diff's texts, which are versions no document holds
        requests::ResolveMergeConflictsHandler::METHOD => background_request_task::<
            requests::ResolveMergeConflictsHandler,
        >(req, BackgroundSchedule::Worker),
        requests::ReconcileMergeImportsHandler::METHOD => background_request_task::<
            requests::ReconcileMergeImportsHandler,
        >(req, BackgroundSchedule::Worker),
        requests::DiffIgnoredRangesHandler::METHOD => background_request_task::<
            requests::DiffIgnoredRangesHandler,
        >(req, BackgroundSchedule::Worker),
        // the class a debugger names a value's type by, which is in no document it has open
        requests::TypeDeclarationHandler::METHOD => background_request_task::<
            requests::TypeDeclarationHandler,
        >(req, BackgroundSchedule::Worker),
        requests::TranspileRequestHandler::METHOD => background_document_request_task::<
            requests::TranspileRequestHandler,
        >(req, BackgroundSchedule::Worker),
        // The client re-asks on every change to keep its injected fragments in step with the
        // buffer, so this is on the typing path in the way semantic tokens are.
        requests::InjectionsRequestHandler::METHOD => background_document_request_task::<
            requests::InjectionsRequestHandler,
        >(
            req, BackgroundSchedule::LatencySensitive
        ),
        // Asked after every keystroke, and answered to what the keystroke after it does — an
        // Enter that indents a suite, a statement moved as a unit — so it is the typing path at
        // its most direct. It parses and nothing more.
        requests::SyntaxOutlineRequestHandler::METHOD => {
            background_document_request_task::<requests::SyntaxOutlineRequestHandler>(
                req,
                BackgroundSchedule::LatencySensitive,
            )
        }
        // Both answer a key just pressed, and what they answer is applied to the text only if
        // nothing has been typed since: a slow answer is a dropped one. Each is a parse or two.
        requests::OnTypeFormattingRequestHandler::METHOD => {
            background_document_request_task::<requests::OnTypeFormattingRequestHandler>(
                req,
                BackgroundSchedule::LatencySensitive,
            )
        }
        requests::CompleteStatementRequestHandler::METHOD => {
            background_document_request_task::<requests::CompleteStatementRequestHandler>(
                req,
                BackgroundSchedule::LatencySensitive,
            )
        }
        requests::ExplainTranspilationHandler::METHOD => background_document_request_task::<
            requests::ExplainTranspilationHandler,
        >(req, BackgroundSchedule::Worker),
        requests::SemanticTokensRequestHandler::METHOD => background_document_request_task::<
            requests::SemanticTokensRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::SemanticTokensRangeRequestHandler::METHOD => background_document_request_task::<
            requests::SemanticTokensRangeRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        requests::SignatureHelpRequestHandler::METHOD => background_document_request_task::<
            requests::SignatureHelpRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::PrepareRenameRequestHandler::METHOD => background_document_request_task::<
            requests::PrepareRenameRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::RenameRequestHandler::METHOD => background_document_request_task::<
            requests::RenameRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::RenameOffersRequestHandler::METHOD => background_document_request_task::<
            requests::RenameOffersRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::ValidateRenameNameHandler::METHOD => background_document_request_task::<
            requests::ValidateRenameNameHandler,
        >(req, BackgroundSchedule::Worker),
        requests::RenameNameSuggestionsHandler::METHOD => background_document_request_task::<
            requests::RenameNameSuggestionsHandler,
        >(req, BackgroundSchedule::Worker),
        requests::CompletionRequestHandler::METHOD => background_document_request_task::<
            requests::CompletionRequestHandler,
        >(
            req, BackgroundSchedule::LatencySensitive
        ),
        requests::SelectionRangeRequestHandler::METHOD => background_document_request_task::<
            requests::SelectionRangeRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::FoldingRangeRequestHandler::METHOD => background_document_request_task::<
            requests::FoldingRangeRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::CodeLensRequestHandler::METHOD => background_document_request_task::<
            requests::CodeLensRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::DocumentSymbolRequestHandler::METHOD => background_document_request_task::<
            requests::DocumentSymbolRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::WorkspaceSymbolRequestHandler::METHOD => background_request_task::<
            requests::WorkspaceSymbolRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        requests::BuildOutputRequestHandler::METHOD => background_request_task::<
            requests::BuildOutputRequestHandler,
        >(req, BackgroundSchedule::Worker),
        // The client is holding a file move open waiting for this, so it is scheduled like the
        // other things a person is watching for rather than as background work.
        requests::WillRenameFilesRequestHandler::METHOD => {
            background_request_task::<requests::WillRenameFilesRequestHandler>(
                req,
                BackgroundSchedule::LatencySensitive,
            )
        }
        requests::TestSubjectsRequestHandler::METHOD => background_document_request_task::<
            requests::TestSubjectsRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::SubjectTestsRequestHandler::METHOD => background_document_request_task::<
            requests::SubjectTestsRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::ModuleNameHandler::METHOD => {
            background_request_task::<requests::ModuleNameHandler>(req, BackgroundSchedule::Worker)
        }
        // The user invoked Unwrap/Remove and waits on a progress for the answer.
        requests::UnwrapRequestHandler::METHOD => background_document_request_task::<
            requests::UnwrapRequestHandler,
        >(
            req, BackgroundSchedule::LatencySensitive
        ),
        requests::DeclarationRequestHandler::METHOD => background_document_request_task::<
            requests::DeclarationRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::PrepareMoveSymbolRequestHandler::METHOD => background_document_request_task::<
            requests::PrepareMoveSymbolRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        // searches the whole project for references, like a rename
        requests::MoveSymbolRequestHandler::METHOD => background_document_request_task::<
            requests::MoveSymbolRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::PrepareMoveMembersRequestHandler::METHOD => background_document_request_task::<
            requests::PrepareMoveMembersRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        requests::PullMembersUpRequestHandler::METHOD => background_document_request_task::<
            requests::PullMembersUpRequestHandler,
        >(req, BackgroundSchedule::Worker),
        requests::PushMembersDownRequestHandler::METHOD => background_document_request_task::<
            requests::PushMembersDownRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        requests::PrepareChangeSignatureRequestHandler::METHOD => {
            background_document_request_task::<requests::PrepareChangeSignatureRequestHandler>(
                req,
                BackgroundSchedule::Worker,
            )
        }
        requests::ChangeSignatureRequestHandler::METHOD => background_document_request_task::<
            requests::ChangeSignatureRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        requests::ExtractSuperclassRequestHandler::METHOD => background_document_request_task::<
            requests::ExtractSuperclassRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        requests::SuperMembersRequestHandler::METHOD => background_document_request_task::<
            requests::SuperMembersRequestHandler,
        >(req, BackgroundSchedule::Worker),
        // asked as Enter is typed, which waits on it
        requests::DocstringStubRequestHandler::METHOD => {
            background_document_request_task::<requests::DocstringStubRequestHandler>(
                req,
                BackgroundSchedule::LatencySensitive,
            )
        }
        // asked while a person waits on the popup, like hover
        requests::ExpressionTypesRequestHandler::METHOD => {
            background_document_request_task::<requests::ExpressionTypesRequestHandler>(
                req,
                BackgroundSchedule::LatencySensitive,
            )
        }
        // asked while a person holds the mouse over a value, like hover
        requests::EvaluatableExpressionRequestHandler::METHOD => {
            background_document_request_task::<requests::EvaluatableExpressionRequestHandler>(
                req,
                BackgroundSchedule::LatencySensitive,
            )
        }
        requests::PlaywrightLocatorRequestHandler::METHOD => {
            background_document_request_task::<requests::PlaywrightLocatorRequestHandler>(
                req,
                BackgroundSchedule::LatencySensitive,
            )
        }
        requests::DocumentSuperMembersRequestHandler::METHOD => background_document_request_task::<
            requests::DocumentSuperMembersRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        // asked once per highlighting pass over a document, like its diagnostics
        requests::DocumentCounterpartsRequestHandler::METHOD => background_document_request_task::<
            requests::DocumentCounterpartsRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        requests::DocumentUsageCountsRequestHandler::METHOD => background_document_request_task::<
            requests::DocumentUsageCountsRequestHandler,
        >(
            req, BackgroundSchedule::Search
        ),
        // both are asked by someone waiting on a shortcut they pressed
        requests::OverridableMembersRequestHandler::METHOD => {
            background_document_request_task::<requests::OverridableMembersRequestHandler>(
                req,
                BackgroundSchedule::LatencySensitive,
            )
        }
        requests::OverrideMembersRequestHandler::METHOD => {
            background_document_request_task::<requests::OverrideMembersRequestHandler>(
                req,
                BackgroundSchedule::LatencySensitive,
            )
        }
        // asked as text is copied and pasted, with the user waiting on the paste to settle
        requests::CopiedImportsRequestHandler::METHOD => {
            background_document_request_task::<requests::CopiedImportsRequestHandler>(
                req,
                BackgroundSchedule::LatencySensitive,
            )
        }
        requests::PastedImportsRequestHandler::METHOD => {
            background_document_request_task::<requests::PastedImportsRequestHandler>(
                req,
                BackgroundSchedule::LatencySensitive,
            )
        }
        requests::PrepareTypeHierarchyRequestHandler::METHOD => background_document_request_task::<
            requests::PrepareTypeHierarchyRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        requests::TypeHierarchySupertypesRequestHandler::METHOD => {
            background_request_task::<requests::TypeHierarchySupertypesRequestHandler>(
                req,
                BackgroundSchedule::Worker,
            )
        }
        requests::TypeHierarchySubtypesRequestHandler::METHOD => background_request_task::<
            requests::TypeHierarchySubtypesRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        requests::PrepareCallHierarchyRequestHandler::METHOD => background_document_request_task::<
            requests::PrepareCallHierarchyRequestHandler,
        >(
            req, BackgroundSchedule::Worker
        ),
        requests::CallHierarchyIncomingCallsRequestHandler::METHOD => {
            background_request_task::<requests::CallHierarchyIncomingCallsRequestHandler>(
                req,
                BackgroundSchedule::Worker,
            )
        }
        requests::CallHierarchyOutgoingCallsRequestHandler::METHOD => {
            background_request_task::<requests::CallHierarchyOutgoingCallsRequestHandler>(
                req,
                BackgroundSchedule::Worker,
            )
        }
        lsp_types::ShutdownRequest::METHOD => sync_request_task::<requests::ShutdownHandler>(req),

        method => {
            tracing::warn!("Received request {method} which does not have a handler");
            let result: Result<()> = Err(Error::new(
                anyhow!("Unknown request: {method}"),
                server::ErrorCode::MethodNotFound,
            ));
            return Task::immediate(id, result);
        }
    }
    .unwrap_or_else(|err| {
        tracing::error!("Encountered error when routing request with ID {id}: {err}");

        Task::sync(move |session, client| {
            if matches!(err.code, ErrorCode::InternalError) {
                client.show_error_message(format!(
                    "ty failed to handle a request from the editor. {}",
                    session.client_name().log_guidance()
                ));
            }

            respond_silent_error(
                id,
                client,
                lsp_server::ResponseError {
                    code: err.code as i32,
                    message: err.to_string(),
                    data: None,
                },
            );
        })
    })
}

pub(super) fn notification(notif: server::Notification) -> Task {
    match LspNotificationMethod::from(notif.method.as_str()) {
        notifications::DidCloseTextDocumentHandler::METHOD => {
            sync_notification_task::<notifications::DidCloseTextDocumentHandler>(notif)
        }
        notifications::DidOpenTextDocumentHandler::METHOD => {
            sync_notification_task::<notifications::DidOpenTextDocumentHandler>(notif)
        }
        notifications::DidChangeTextDocumentHandler::METHOD => {
            sync_notification_task::<notifications::DidChangeTextDocumentHandler>(notif)
        }
        notifications::DidOpenNotebookHandler::METHOD => {
            sync_notification_task::<notifications::DidOpenNotebookHandler>(notif)
        }
        notifications::DidChangeNotebookHandler::METHOD => {
            sync_notification_task::<notifications::DidChangeNotebookHandler>(notif)
        }
        notifications::DidCloseNotebookHandler::METHOD => {
            sync_notification_task::<notifications::DidCloseNotebookHandler>(notif)
        }
        notifications::DidSaveTextDocumentHandler::METHOD => {
            sync_notification_task::<notifications::DidSaveTextDocumentHandler>(notif)
        }
        notifications::DidChangeWatchedFiles::METHOD => {
            sync_notification_task::<notifications::DidChangeWatchedFiles>(notif)
        }
        notifications::DidCreateFiles::METHOD => {
            sync_notification_task::<notifications::DidCreateFiles>(notif)
        }
        notifications::DidChangeWorkspaceFoldersHandler::METHOD => {
            sync_notification_task::<notifications::DidChangeWorkspaceFoldersHandler>(notif)
        }
        lsp_types::CancelNotification::METHOD => {
            sync_notification_task::<notifications::CancelNotificationHandler>(notif)
        }
        lsp_types::SetTraceNotification::METHOD => {
            tracing::trace!("Ignoring `setTrace` notification");
            return Task::nothing();
        }

        method => {
            tracing::warn!("Received notification {method} which does not have a handler.");
            return Task::nothing();
        }
    }
    .unwrap_or_else(|err| {
        tracing::error!("Encountered error when routing notification: {err}");
        Task::sync(move |session, client| {
            if matches!(err.code, ErrorCode::InternalError) {
                client.show_error_message(format!(
                    "ty failed to handle a notification from the editor. {}",
                    session.client_name().log_guidance()
                ));
            }
        })
    })
}

fn sync_request_task<R: traits::SyncRequestHandler>(req: server::Request) -> Result<Task>
where
    <<R as RequestHandler>::RequestType as Request>::Params: UnwindSafe,
{
    let (id, params) = cast_request::<R>(req)?;
    Ok(Task::sync(move |session, client: &Client| {
        let _span = tracing::debug_span!("request", %id, method = %R::METHOD).entered();
        let result = R::run(session, client, params);
        respond::<R>(&id, result, client, session.client_name().log_guidance());
    }))
}

fn background_request_task<R: traits::BackgroundRequestHandler>(
    req: server::Request,
    schedule: BackgroundSchedule,
) -> Result<Task>
where
    <<R as RequestHandler>::RequestType as Request>::Params: UnwindSafe,
{
    let retry = R::RETRY_ON_CANCELLATION.then(|| req.clone());
    let (id, mut params) = cast_request::<R>(req)?;

    let build = move |session: &Session| -> Box<dyn FnOnce(&Client) + Send> {
        let cancellation_token = session
            .request_queue()
            .incoming()
            .cancellation_token(&id)
            .expect("request should have been tested for cancellation before scheduling");

        R::prepare_params(session, &mut params);

        // SAFETY: The `snapshot` is safe to move across the unwind boundary because it is not used
        // after unwinding.
        let snapshot = AssertUnwindSafe(session.snapshot_session());
        let log_guidance = snapshot.0.client_name().log_guidance();

        Box::new(move |client| {
            let _span = tracing::debug_span!("request", %id, method = %R::METHOD).entered();

            // Test again if the request was cancelled since it was scheduled on the background task
            // and, if so, return early
            if cancellation_token.is_cancelled() {
                tracing::debug!(
                    "Ignoring request id={id} method={} because it was cancelled",
                    R::METHOD
                );

                // We don't need to send a response here because the `cancel` notification
                // handler already responded with a message.
                return;
            }

            // the parallel work the request starts stops when the client cancels it
            if let Err(error) = ruff_db::panic::catch_unwind(|| {
                let snapshot = snapshot;
                cancellation_token
                    .scope()
                    .enter(|| R::handle_request(&id, snapshot.0, client, params));
            }) {
                panic_response::<R>(&id, client, &error, retry, log_guidance);
            }
        })
    };
    Ok(Task::background(
        schedule,
        Some(R::salsa_cancellation_error),
        build,
    ))
}

fn background_document_request_task<R: traits::BackgroundDocumentRequestHandler>(
    mut req: server::Request,
    schedule: BackgroundSchedule,
) -> Result<Task>
where
    <<R as RequestHandler>::RequestType as Request>::Params: UnwindSafe,
{
    // Asked again as it came, the named text included, whether after a salsa cancellation or
    // after being held for its text.
    let as_sent = req.clone();
    let retry = R::RETRY_ON_CANCELLATION.then(|| as_sent.clone());
    let asked = TextHash::take_from(&mut req.params).with_failure_code(ErrorCode::InvalidParams)?;
    let (id, params) = cast_request::<R>(req)?;

    let build = move |session: &Session| -> Box<dyn FnOnce(&Client) + Send> {
        let cancellation_token = session
            .request_queue()
            .incoming()
            .cancellation_token(&id)
            .expect("request should have been tested for cancellation before scheduling");

        let uri = R::document_uri(&params).into_owned();
        let revision = session.revision();

        let snapshot = match session.snapshot_document(&uri) {
            // the client has said what text it means, and opening the document is how it arrives,
            // unless the handler answers a file read from disk as it answers the client's buffer
            Ok(snapshot)
                if asked.is_some()
                    && !R::ANSWERS_CLOSED_DOCUMENTS
                    && matches!(snapshot.document(), DocumentRequestTarget::Closed { .. }) =>
            {
                return Box::new(move |client| client.hold(as_sent, revision));
            }
            Ok(snapshot) => snapshot,
            // no file to read: the text can only come from the client opening it
            Err(_) if asked.is_some() => {
                return Box::new(move |client| client.hold(as_sent, revision));
            }
            Err(_) => {
                let reason = format!("Document {uri} is neither open nor a supported closed file");
                tracing::warn!(
                    "Ignoring request id={id} method={} because {reason}",
                    R::METHOD
                );
                return Box::new(|client| {
                    respond_silent_error(
                        id,
                        client,
                        lsp_server::ResponseError {
                            code: lsp_server::ErrorCode::InvalidParams as i32,
                            message: reason,
                            data: None,
                        },
                    );
                });
            }
        };

        let path = snapshot.document().notebook_or_file_path();
        let db = session.project_db(path).clone();
        let log_guidance = snapshot.client_name().log_guidance();

        Box::new(move |client| {
            let _span = tracing::debug_span!("request", %id, method = %R::METHOD).entered();

            // Test again if the request was cancelled since it was scheduled on the background task
            // and, if so, return early
            if cancellation_token.is_cancelled() {
                tracing::debug!(
                    "Ignoring request id={id} method={} because it was cancelled",
                    R::METHOD
                );

                // We don't need to send a response here because the `cancel` notification
                // handler already responded with a message.
                return;
            }

            // a cancellation from the client stops the request where it is, whether on this
            // thread or in the parallel work it starts
            let scope = cancellation_token.scope();
            scope.register(&db);
            if let Err(error) = ruff_db::panic::catch_unwind(|| {
                scope.enter(|| salsa::attach(&db, || {
                    if let Some(asked) = asked
                        && !holds_text(&db, &snapshot, asked)
                    {
                        tracing::debug!(
                            "Request id={id} method={} asks about text {asked}, which {uri} does not hold yet",
                            R::METHOD
                        );
                        client.hold(as_sent, revision);
                        return;
                    }
                    R::handle_request(&id, &db, snapshot, client, params);
                }));
            }) {
                panic_response::<R>(&id, client, &error, retry, log_guidance);
            }
        })
    };
    Ok(Task::background(
        schedule,
        Some(R::salsa_cancellation_error),
        build,
    ))
}

/// Whether the text the document of `snapshot` names is the text a client asked about.
///
/// For a document the client has opened, that is the text the client sent, and for a notebook
/// cell it is the cell's own text rather than the notebook's cells joined together. For one it
/// has not opened, it is the file as the server reads it. The hash is taken fresh: a text asked
/// about is usually the one the client just sent, and nothing is cached against it yet.
fn holds_text(db: &ProjectDatabase, snapshot: &DocumentSnapshot, asked: TextHash) -> bool {
    let document = snapshot.document();
    match db.document_at_uri(document.uri()) {
        Some(open) => open
            .as_text()
            .is_some_and(|text| TextHash::of(text.contents()) == asked),
        None => document
            .to_notebook_or_file(db)
            .is_some_and(|file| TextHash::of(source_text(db, file).as_str()) == asked),
    }
}

fn panic_response<R>(
    id: &RequestId,
    client: &Client,
    error: &PanicError,
    request: Option<lsp_server::Request>,
    log_guidance: &str,
) where
    R: traits::RetriableRequestHandler,
{
    // Check if the request was canceled due to some modifications to the salsa database.
    if error.payload.downcast_ref::<salsa::Cancelled>().is_some() {
        // If the query supports retry, re-queue the request.
        // The query is still likely to succeed if the user modified any other document.
        if let Some(request) = request {
            tracing::debug!(
                "request id={} method={} was cancelled by salsa, re-queueing for retry",
                request.id,
                request.method
            );
            client.retry(request);
        } else {
            tracing::debug!(
                "request id={} was cancelled by salsa, sending content modified",
                id
            );
            respond_silent_error(id.clone(), client, R::salsa_cancellation_error());
        }
    } else {
        respond::<R>(
            id,
            Err(Error {
                code: lsp_server::ErrorCode::InternalError,
                error: anyhow!("request handler {error}"),
            }),
            client,
            log_guidance,
        );
    }
}

fn sync_notification_task<N: traits::SyncNotificationHandler>(
    notif: server::Notification,
) -> Result<Task> {
    let (id, params) = cast_notification::<N>(notif)?;
    Ok(Task::sync(move |session, client| {
        let _span = tracing::debug_span!("notification", method = %N::METHOD).entered();
        if let Err(err) = N::run(session, client, params) {
            tracing::error!("An error occurred while running {id}: {err}");
            client.show_error_message(format!(
                "ty encountered a problem. {}",
                session.client_name().log_guidance()
            ));

            return;
        }

        // If there's a pending workspace diagnostic long-polling request,
        // resume it, but only if the session revision changed (e.g. because some document changed).
        session.resume_suspended_workspace_diagnostic_requests(client);
    }))
}

#[expect(dead_code)]
fn background_notification_thread<N>(
    req: server::Notification,
    schedule: BackgroundSchedule,
) -> Result<Task>
where
    N: traits::BackgroundDocumentNotificationHandler,
    <<N as NotificationHandler>::NotificationType as Notification>::Params: UnwindSafe,
{
    let (id, params) = cast_notification::<N>(req)?;
    let build = move |session: &Session| -> Box<dyn FnOnce(&Client) + Send> {
        let uri = N::document_uri(&params);
        // Requiring an open document here assumes the notification is invalid for closed documents.
        // TODO: Revisit this check before routing a notification that can target closed documents through
        // `background_notification_thread`. Note that `snapshot_document` can already resolve closed files.
        let Ok(snapshot) = session
            .open_document_handle(&uri)
            .and_then(|_| session.snapshot_document(&uri))
        else {
            let reason = format!("Document {uri} is not open in the session");
            tracing::warn!(
                "Ignoring notification id={id} method={} because {reason}",
                N::METHOD
            );
            return Box::new(|_| {});
        };

        let log_guidance = snapshot.client_name().log_guidance();

        Box::new(move |client| {
            let _span = tracing::debug_span!("notification", method = %N::METHOD).entered();

            let result = match ruff_db::panic::catch_unwind(|| {
                N::run_with_snapshot(snapshot, client, params)
            }) {
                Ok(result) => result,
                Err(panic) => {
                    tracing::error!("An error occurred while running {id}: {panic}");
                    client.show_error_message(format!("ty encountered a panic. {log_guidance}"));
                    return;
                }
            };

            if let Err(err) = result {
                tracing::error!("An error occurred while running {id}: {err}");
                client.show_error_message(format!("ty encountered a problem. {log_guidance}"));
            }
        })
    };
    Ok(Task::background(schedule, None, build))
}

/// Tries to cast a serialized request from the server into
/// a parameter type for a specific request handler.
/// It is *highly* recommended to not override this function in your
/// implementation.
fn cast_request<Req>(
    request: server::Request,
) -> Result<(
    RequestId,
    <<Req as RequestHandler>::RequestType as Request>::Params,
)>
where
    Req: RequestHandler,
    <<Req as RequestHandler>::RequestType as Request>::Params: UnwindSafe,
{
    request
        .extract(Req::METHOD.as_str())
        .map_err(|err| match err {
            json_err @ server::ExtractError::JsonError { .. } => {
                anyhow::anyhow!("JSON parsing failure:\n{json_err}")
            }
            server::ExtractError::MethodMismatch(_) => {
                unreachable!(
                    "A method mismatch should not be possible here \
                    unless you've used a different handler (`Req`) \
                    than the one whose method name was matched against earlier."
                )
            }
        })
        .with_failure_code(server::ErrorCode::InvalidParams)
}

/// Sends back a response to the client, but only if the request wasn't cancelled.
fn respond<Req>(
    id: &RequestId,
    result: Result<<<Req as RequestHandler>::RequestType as Request>::Result>,
    client: &Client,
    log_guidance: &str,
) where
    Req: RequestHandler,
{
    if let Err(err) = &result {
        // a deliberate refusal is an answer, not a failure of the server
        if matches!(err.code, ErrorCode::RequestFailed) {
            tracing::debug!("Request ID {id} was refused: {err}");
        } else {
            tracing::error!("An error occurred with request ID {id}: {err}");
        }
        report_unexpected_failure(client, err, log_guidance);
    }
    client.respond(id, result);
}

/// Tells the user the server has a problem, when it actually has one.
///
/// A handler that deliberately refuses — a rename it could not carry out in full,
/// say — answers with an error whose message *is* the explanation, and the editor
/// shows that message where the user asked. A popup on top of it saying the server
/// hit a problem would be a lie. This is the same line the request-routing path
/// draws for the errors it handles.
fn report_unexpected_failure(client: &Client, error: &Error, log_guidance: &str) {
    if matches!(error.code, ErrorCode::InternalError) {
        client.show_error_message(format!("ty encountered a problem. {log_guidance}"));
    }
}

/// Sends back an error response to the server using a [`Client`] without showing a warning
/// to the user.
fn respond_silent_error(id: RequestId, client: &Client, error: lsp_server::ResponseError) {
    client.respond_err(id, error);
}

/// Tries to cast a serialized request from the server into
/// a parameter type for a specific request handler.
fn cast_notification<N>(
    notification: server::Notification,
) -> Result<(
    LspNotificationMethod<'static>,
    <<N as NotificationHandler>::NotificationType as Notification>::Params,
)>
where
    N: NotificationHandler,
{
    Ok((
        N::METHOD,
        notification
            .extract(N::METHOD.as_str())
            .map_err(|err| match err {
                json_err @ server::ExtractError::JsonError { .. } => {
                    anyhow::anyhow!("JSON parsing failure:\n{json_err}")
                }
                server::ExtractError::MethodMismatch(_) => {
                    unreachable!(
                        "A method mismatch should not be possible here \
                        unless you've used a different handler (`N`) \
                        than the one whose method name was matched against earlier."
                    )
                }
            })
            .with_failure_code(server::ErrorCode::InvalidParams)?,
    ))
}

pub(crate) struct Error {
    pub(crate) code: server::ErrorCode,
    pub(crate) error: anyhow::Error,
}

/// A trait to convert result types into the server result type, [`super::Result`].
trait LSPResult<T> {
    fn with_failure_code(self, code: server::ErrorCode) -> super::Result<T>;
}

impl<T, E: Into<anyhow::Error>> LSPResult<T> for core::result::Result<T, E> {
    fn with_failure_code(self, code: server::ErrorCode) -> super::Result<T> {
        self.map_err(|err| Error::new(err.into(), code))
    }
}

impl Error {
    fn new(err: anyhow::Error, code: server::ErrorCode) -> Self {
        Self { code, error: err }
    }
}

// Right now, we treat the error code as invisible data that won't
// be printed.
impl std::fmt::Debug for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}
