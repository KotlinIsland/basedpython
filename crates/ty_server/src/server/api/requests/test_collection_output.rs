//! `by/testCollectionOutput` — what the last collection of a project wrote, and how it ran
//!
//! a collection that fails says so in `by/testItems` as no more than its errors and a reason, and
//! this is where a client shows the rest: `by`'s own staging output and pytest's standard output
//! and error, in the order they were written ([`crate::session::test_collection`]). it answers for
//! the last collection of the project to have finished, whatever it found, and `null` before any
//! has

use lsp_types::{LspRequestMethod, MessageDirection, Request, Uri};
use ruff_db::system::{SystemPath, SystemPathBuf};
use ty_project::{Db as _, ProjectDatabase};

use super::test_items::UNTRUSTED;
use crate::server::api::traits::{
    BackgroundRequestHandler, RequestHandler, RetriableRequestHandler,
};
use crate::session::client::Client;
use crate::session::test_collection::CollectionRun;
use crate::session::{SessionSnapshot, TestCollection};

pub(crate) enum TestCollectionOutputRequest {}

impl Request for TestCollectionOutputRequest {
    type Params = Option<TestCollectionOutputParams>;
    type Result = Option<TestCollectionOutput>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/testCollectionOutput");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// The project whose collection to answer for, or no `params` at all.
#[derive(Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TestCollectionOutputParams {
    /// A file or directory of the project, as a `uri` of `by/testItems` names a file: the
    /// project is the one whose root is the closest above it. Absent for the first project, the
    /// only one of a workspace of one folder.
    #[serde(default)]
    uri: Option<Uri>,
}

/// how the last collection ran and what it wrote
#[derive(Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TestCollectionOutput {
    /// The command the server ran, its program first. Absent for a collection that was never
    /// started.
    command: Option<Vec<String>>,
    /// The directory it ran in, the project's root.
    cwd: String,
    /// Absent for a collection that did not end with one, as one that was never started.
    exit_code: Option<i32>,
    duration_ms: Option<u64>,
    /// When it started, in RFC 3339.
    started_at: Option<String>,
    /// What it wrote, or why it was never started.
    output: String,
    /// Whether some of `output` was cut from its middle.
    cut: bool,
}

impl TestCollectionOutput {
    fn of(run: &CollectionRun) -> Self {
        let (output, cut) = run.output.text();
        TestCollectionOutput {
            command: run.command.clone(),
            cwd: run.cwd.to_string(),
            exit_code: run.exit_code,
            duration_ms: run
                .duration
                .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)),
            started_at: run.started_at.map(|started| started.to_string()),
            output,
            cut,
        }
    }
}

pub(crate) struct TestCollectionOutputHandler;

impl RequestHandler for TestCollectionOutputHandler {
    type RequestType = TestCollectionOutputRequest;
}

impl BackgroundRequestHandler for TestCollectionOutputHandler {
    /// in a workspace the client does not trust, nothing is collected while the tests are to be
    /// pytest's, which `by/testItems` says as `collectionUnavailable`: the answer is the same
    /// reason. `null` for a `uri` no project holds
    fn run(
        snapshot: &SessionSnapshot,
        _client: &Client,
        params: Option<TestCollectionOutputParams>,
    ) -> crate::server::Result<Option<TestCollectionOutput>> {
        let uri = params.and_then(|params| params.uri);
        let key = match &uri {
            Some(uri) => project_key(snapshot.projects_with_keys(), uri),
            None => snapshot.projects_with_keys().next().map(|(key, _)| key),
        };
        let Some(key) = key else {
            return Ok(None);
        };
        let collections = snapshot.test_collections();
        let setting = snapshot.global_settings().test_collection();
        if !snapshot.is_workspace_trusted() && collections.wanted(setting) == TestCollection::Pytest
        {
            return Ok(Some(TestCollectionOutput::of(&CollectionRun::not_run(
                key.to_path_buf(),
                UNTRUSTED,
            ))));
        }
        Ok(collections
            .run(key)
            .map(|run| TestCollectionOutput::of(&run)))
    }
}

/// the root the session registers the project of `uri` under, of `projects`, each with its root:
/// the project whose root is the closest above the file or directory of `uri`
pub(super) fn project_key<'a>(
    projects: impl Iterator<Item = (&'a SystemPath, &'a ProjectDatabase)>,
    uri: &Uri,
) -> Option<&'a SystemPath> {
    let path = SystemPathBuf::from_path_buf(uri.to_file_path().ok()?).ok()?;
    projects
        .filter(|(_, db)| path.starts_with(db.project().root(*db)))
        .max_by_key(|(_, db)| db.project().root(*db).components().count())
        .map(|(key, _)| key)
}

impl RetriableRequestHandler for TestCollectionOutputHandler {}
