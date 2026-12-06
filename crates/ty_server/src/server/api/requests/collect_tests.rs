//! `by/collectTests` — have pytest collect a project now, and answer once it has
//!
//! `by/testItems` never waits for a collection, and asks for none while the last one is current,
//! so this is how a client that knows of a change the server does not, as a package installed in
//! the environment, has the tests collected again. it ends the collection running, as a change
//! does, so that what it answers with is of the project as it was when the client asked, and it is
//! answered once that collection, or a later one, has finished
//! ([`crate::session::test_collection`]). while the tests are read from the text, it is the one
//! collection that runs, and it moves nothing: its answer has what pytest collected, and
//! `by/testItems` goes on reading the text
//!
//! it is asked for on the main loop, and answered on a worker, with a snapshot of the session
//! taken once the collections have finished, as one held while they run would hold up every edit.
//! it waits for as long as the collection runs, with no time limit: a request whose collection
//! never ends is answered only once the client cancels it, or the server shuts down

use std::panic::AssertUnwindSafe;

use lsp_server::{ErrorCode, RequestId, ResponseError};
use lsp_types::{LspRequestMethod, MessageDirection, Request, Uri};
use ruff_db::system::{SystemPath, SystemPathBuf};

use super::test_collection_output::project_key;
use super::test_items::{TestItemsResponse, collected_answer};
use crate::server::Action;
use crate::server::api::traits::RequestHandler;
use crate::server::schedule::{BackgroundSchedule, Task};
use crate::session::Session;
use crate::session::client::Client;

pub(crate) enum CollectTestsRequest {}

impl Request for CollectTestsRequest {
    type Params = Option<CollectTestsParams>;
    type Result = Option<TestItemsResponse>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/collectTests");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// The project to collect, or no `params` at all.
///
/// Read only from an object: serde reads a struct from an array too, by position, so `[]` would
/// otherwise ask for every project, where `{"foo": 1}` is refused.
#[derive(Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(try_from = "serde_json::Map<String, serde_json::Value>")]
pub(crate) struct CollectTestsParams {
    /// A file or directory of the project, as `by/testCollectionOutput` is given one: the project
    /// is the one whose root is the closest above it. Absent for every project, where
    /// `by/testCollectionOutput` is of the first.
    uri: Option<Uri>,
}

/// the fields of [`CollectTestsParams`], read from the object it is given
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CollectTestsFields {
    #[serde(default)]
    uri: Option<Uri>,
}

impl TryFrom<serde_json::Map<String, serde_json::Value>> for CollectTestsParams {
    type Error = serde_json::Error;

    fn try_from(object: serde_json::Map<String, serde_json::Value>) -> Result<Self, Self::Error> {
        let CollectTestsFields { uri } = serde_json::from_value(serde_json::Value::Object(object))?;
        Ok(CollectTestsParams { uri })
    }
}

pub(crate) struct CollectTestsHandler;

impl RequestHandler for CollectTestsHandler {
    type RequestType = CollectTestsRequest;
}

/// asks for a collection of each project the request `id` names, which it is answered once they
/// have finished, or `null` at once when it names none
pub(in crate::server) fn start(
    session: &Session,
    client: &Client,
    id: RequestId,
    params: Option<CollectTestsParams>,
) {
    let keys: Vec<SystemPathBuf> = match params.and_then(|params| params.uri) {
        Some(uri) => project_key(session.projects_with_keys(), &uri)
            .map(SystemPath::to_path_buf)
            .into_iter()
            .collect(),
        None => session
            .projects_with_keys()
            .map(|(key, _)| key.to_path_buf())
            .collect(),
    };
    if keys.is_empty() {
        client.respond(&id, Ok(None::<TestItemsResponse>));
        return;
    }
    session.collect_tests_now(keys, id, client);
}

/// answers the request `id` about the projects registered under `keys`, whose collections have
/// finished, from a snapshot of the session as it is now. an edit that cancels putting the answer
/// together has it put together again
pub(in crate::server) fn answer(id: RequestId, keys: Vec<SystemPathBuf>) -> Task {
    Task::background(
        BackgroundSchedule::Worker,
        None,
        move |session: &Session| {
            let cancellation_token = session.request_queue().incoming().cancellation_token(&id);
            // SAFETY: The `snapshot` is safe to move across the unwind boundary because it is not
            // used after unwinding.
            let snapshot = AssertUnwindSafe(session.snapshot_session());
            Box::new(move |client| {
                let _span =
                    tracing::debug_span!("request", %id, method = "by/collectTests").entered();
                // answered as cancelled already
                if cancellation_token.is_none_or(|token| token.is_cancelled()) {
                    return;
                }
                match ruff_db::panic::catch_unwind(|| collected_answer(&snapshot.0, &keys)) {
                    Ok(Some(answered)) => answered.respond(&id, &snapshot.0, client, Some),
                    Ok(None) => client.respond(&id, Ok(None::<TestItemsResponse>)),
                    Err(error) if error.payload.downcast_ref::<salsa::Cancelled>().is_some() => {
                        client.queue_action(Action::AnswerCollectTests { id, keys });
                    }
                    Err(error) => {
                        tracing::error!("Failed to answer a request for a collection: {error}");
                        client.respond_err(
                            id,
                            ResponseError {
                                code: ErrorCode::InternalError as i32,
                                message: format!("request handler {error}"),
                                data: None,
                            },
                        );
                    }
                }
            })
        },
    )
}
