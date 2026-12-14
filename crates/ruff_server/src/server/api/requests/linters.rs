//! `buff/linters` — the linters the linter's rules come from, for an editor to group them by
//!
//! the answer is `buff linter --output-format json`'s, from the one listing both share, and each
//! rule `buff/rules` answers names its linter by the `prefix` here

use lsp_types::{LspRequestMethod, MessageDirection, Request};
use ruff_linter::linter_info::{LinterInfo, linters};

use crate::server::api::traits::{BackgroundRequestHandler, RequestHandler};
use crate::session::{Client, Session};

pub(crate) enum LintersRequest {}

impl Request for LintersRequest {
    type Params = Option<LintersParams>;
    type Result = Vec<LinterInfo>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("buff/linters");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// nothing, an empty object or no `params` at all: the linters are the server's, whatever the
/// project. a field this server does not know is ignored, so a client written for a later `buff`
/// that sends one is still answered
#[derive(Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::empty_structs_with_brackets,
    reason = "the brackets make it the empty object a client sends, which a unit struct is not"
)]
pub(crate) struct LintersParams {}

pub(crate) struct LintersHandler;

impl RequestHandler for LintersHandler {
    type RequestType = LintersRequest;
}

impl BackgroundRequestHandler for LintersHandler {
    // the linters are a compiled-in table; there is no session state to snapshot
    type Snapshot = ();

    fn snapshot(_session: &Session, _params: &Option<LintersParams>) {}

    fn run_with_snapshot(
        (): (),
        _client: &Client,
        _params: Option<LintersParams>,
    ) -> crate::server::Result<Vec<LinterInfo>> {
        Ok(linters())
    }
}
