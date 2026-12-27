//! `textDocument/formatting` and `textDocument/rangeFormatting`, which format as `by format` does,
//! and what an editor shows of a document's code style: `by/formatSettings`, the settings it is
//! formatted with, and `by/formatSample`, a piece of code formatted as the document would be
//!
//! the settings are the server's to say. an editor reading `line-length` out of a file itself would
//! pick the wrong file, and miss the overrides and the defaults

use std::borrow::Cow;

use lsp_types::{
    DocumentFormattingParams, DocumentFormattingRequest, DocumentRangeFormattingParams,
    DocumentRangeFormattingRequest, LspRequestMethod, MessageDirection, Request,
    TextDocumentIdentifier, TextEdit, Uri,
};
use ruff_server::{FormatSettings, OpenDocument};
use ty_project::ProjectDatabase;

use crate::server::api::LSPResult;
use crate::server::api::traits::{
    BackgroundDocumentRequestHandler, RequestHandler, RetriableRequestHandler,
};
use crate::session::DocumentSnapshot;
use crate::session::client::Client;

/// the document for the formatter, `None` where it isn't formatted
fn document(db: &ProjectDatabase, snapshot: &DocumentSnapshot) -> Option<OpenDocument> {
    snapshot.document_for(snapshot.formatter(), db)
}

pub(crate) struct FormatHandler;

impl RequestHandler for FormatHandler {
    type RequestType = DocumentFormattingRequest;
}

impl BackgroundDocumentRequestHandler for FormatHandler {
    fn document_uri(params: &DocumentFormattingParams) -> Cow<'_, Uri> {
        Cow::Borrowed(&params.text_document.uri)
    }

    fn run_with_snapshot(
        db: &ProjectDatabase,
        snapshot: &DocumentSnapshot,
        _client: &Client,
        _params: DocumentFormattingParams,
    ) -> crate::server::Result<Option<Vec<TextEdit>>> {
        document(db, snapshot)
            .map_or(Ok(None), |document| document.format())
            .with_failure_code(lsp_server::ErrorCode::InternalError)
    }
}

impl RetriableRequestHandler for FormatHandler {}

pub(crate) struct FormatRangeHandler;

impl RequestHandler for FormatRangeHandler {
    type RequestType = DocumentRangeFormattingRequest;
}

impl BackgroundDocumentRequestHandler for FormatRangeHandler {
    fn document_uri(params: &DocumentRangeFormattingParams) -> Cow<'_, Uri> {
        Cow::Borrowed(&params.text_document.uri)
    }

    fn run_with_snapshot(
        db: &ProjectDatabase,
        snapshot: &DocumentSnapshot,
        _client: &Client,
        params: DocumentRangeFormattingParams,
    ) -> crate::server::Result<Option<Vec<TextEdit>>> {
        document(db, snapshot)
            .map_or(Ok(None), |document| document.format_range(params.range))
            .with_failure_code(lsp_server::ErrorCode::InternalError)
    }
}

impl RetriableRequestHandler for FormatRangeHandler {}

pub(crate) enum FormatSettingsRequest {}

impl Request for FormatSettingsRequest {
    type Params = FormatSettingsParams;
    type Result = Option<FormatSettings>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/formatSettings");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// the document to answer for. a field it does not name is ignored
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FormatSettingsParams {
    text_document: TextDocumentIdentifier,
}

pub(crate) struct FormatSettingsHandler;

impl RequestHandler for FormatSettingsHandler {
    type RequestType = FormatSettingsRequest;
}

impl BackgroundDocumentRequestHandler for FormatSettingsHandler {
    fn document_uri(params: &FormatSettingsParams) -> Cow<'_, Uri> {
        Cow::Borrowed(&params.text_document.uri)
    }

    /// `null` for a document that isn't formatted
    fn run_with_snapshot(
        db: &ProjectDatabase,
        snapshot: &DocumentSnapshot,
        _client: &Client,
        _params: FormatSettingsParams,
    ) -> crate::server::Result<Option<FormatSettings>> {
        Ok(document(db, snapshot).and_then(|document| document.format_settings()))
    }
}

impl RetriableRequestHandler for FormatSettingsHandler {}

pub(crate) enum FormatSampleRequest {}

impl Request for FormatSampleRequest {
    type Params = FormatSampleParams;
    type Result = Option<String>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/formatSample");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// the sample, and the document to format it as. a field it does not name is ignored
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FormatSampleParams {
    text_document: TextDocumentIdentifier,
    /// the code to format. it is not the document's own text, and the document is left as it is
    text: String,
}

pub(crate) struct FormatSampleHandler;

impl RequestHandler for FormatSampleHandler {
    type RequestType = FormatSampleRequest;
}

impl BackgroundDocumentRequestHandler for FormatSampleHandler {
    fn document_uri(params: &FormatSampleParams) -> Cow<'_, Uri> {
        Cow::Borrowed(&params.text_document.uri)
    }

    /// `null` for a document that isn't formatted, and for a sample that does not parse
    fn run_with_snapshot(
        db: &ProjectDatabase,
        snapshot: &DocumentSnapshot,
        _client: &Client,
        params: FormatSampleParams,
    ) -> crate::server::Result<Option<String>> {
        document(db, snapshot)
            .map_or(Ok(None), |document| document.format_sample(params.text))
            .with_failure_code(lsp_server::ErrorCode::InternalError)
    }
}

impl RetriableRequestHandler for FormatSampleHandler {}
