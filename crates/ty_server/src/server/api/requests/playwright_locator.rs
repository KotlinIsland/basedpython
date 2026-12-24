//! `by/playwrightLocator`: the selector of the playwright locator at a position
//!
//! an editor that runs a test in a browser it owns highlights in the page what a locator in the
//! source finds. playwright is asked by selector, and which one a chain of `get_by_role`,
//! `filter` and `nth` stands for is a question about the program. see
//! [`ty_ide::playwright_locator`] for what is answered

use std::borrow::Cow;

use lsp_types::{
    LspRequestMethod, MessageDirection, Position, Range, Request, TextDocumentIdentifier, Uri,
};
use ty_ide::playwright_locator;
use ty_project::{ProjectDatabase, SemanticDb as _};

use crate::document::{PositionExt, ToRangeExt};
use crate::server::api::traits::{
    BackgroundDocumentRequestHandler, RequestHandler, RetriableRequestHandler,
};
use crate::session::DocumentSnapshot;
use crate::session::client::Client;

pub(crate) enum PlaywrightLocatorRequest {}

impl Request for PlaywrightLocatorRequest {
    type Params = PlaywrightLocatorParams;
    type Result = Option<PlaywrightLocatorAnswer>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/playwrightLocator");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// the position to answer for
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PlaywrightLocatorParams {
    text_document: TextDocumentIdentifier,
    position: Position,
    /// the attribute `get_by_test_id` reads, where the project sets one with
    /// `selectors.set_test_id_attribute`
    #[serde(default = "default_test_id_attribute")]
    test_id_attribute: String,
}

fn default_test_id_attribute() -> String {
    "data-testid".to_owned()
}

/// the locator, as where it is in the document, and what it finds
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlaywrightLocatorAnswer {
    range: Range,
    /// the selector, in the form playwright's own locators hold
    selector: String,
}

pub(crate) struct PlaywrightLocatorRequestHandler;

impl RequestHandler for PlaywrightLocatorRequestHandler {
    type RequestType = PlaywrightLocatorRequest;
}

impl BackgroundDocumentRequestHandler for PlaywrightLocatorRequestHandler {
    fn document_uri(params: &PlaywrightLocatorParams) -> Cow<'_, Uri> {
        Cow::Borrowed(&params.text_document.uri)
    }

    /// `null` when language services are off, for a template, where the position is on no
    /// locator, and for one whose selector only a run knows
    fn run_with_snapshot(
        db: &ProjectDatabase,
        snapshot: &DocumentSnapshot,
        _client: &Client,
        params: PlaywrightLocatorParams,
    ) -> crate::server::Result<Option<PlaywrightLocatorAnswer>> {
        if snapshot
            .workspace_settings()
            .is_language_services_disabled()
        {
            return Ok(None);
        }
        if snapshot.is_django_template() {
            return Ok(None);
        }

        let Some(file) = snapshot.document().to_notebook_or_file(db) else {
            return Ok(None);
        };
        let Some(offset) =
            params
                .position
                .to_text_size(db, file, snapshot.document().uri(), snapshot.encoding())
        else {
            return Ok(None);
        };

        let Some(locator) =
            playwright_locator(db, db.program_file(file), offset, &params.test_id_attribute)
        else {
            return Ok(None);
        };
        let Some(range) = locator
            .range
            .to_lsp_range(db, file, snapshot.encoding())
            .map(|range| range.local_range())
        else {
            return Ok(None);
        };
        Ok(Some(PlaywrightLocatorAnswer {
            range,
            selector: locator.selector,
        }))
    }
}

impl RetriableRequestHandler for PlaywrightLocatorRequestHandler {}
