//! `buff/formatSample` — a piece of code laid out as `buff` would lay out a document
//!
//! an editor previewing the project's code style has to show what the formatter will do, and only
//! the formatter knows: the settings `buff/formatSettings` answers say how wide a line is and
//! which quotes it takes, not where a call is split or a trailing comma added. so the editor sends
//! its sample, and `buff` formats it as it would format the document named, in that document's
//! dialect and with the settings that document resolves to

use lsp_types::{LspRequestMethod, MessageDirection, Request, TextDocumentIdentifier};

use crate::edit::TextDocument;
use crate::format::FormatResult;
use crate::resolve::is_document_excluded_for_formatting;
use crate::server::Result;
use crate::server::api::LSPResult;
use crate::session::{Client, DocumentSnapshot};

use super::format::keep_cell_trailing_newline;

pub(crate) enum FormatSampleRequest {}

impl Request for FormatSampleRequest {
    type Params = FormatSampleParams;
    type Result = Option<String>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("buff/formatSample");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// the sample, and the document to format it as. a field it does not name, a `workDoneToken`
/// among them, is ignored, as LSP's own requests ignore one
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FormatSampleParams {
    text_document: TextDocumentIdentifier,
    /// the code to format. it is not the document's own text, and the document is left as it is
    text: String,
}

pub(crate) struct FormatSampleHandler;

impl super::RequestHandler for FormatSampleHandler {
    type RequestType = FormatSampleRequest;
}

impl super::BackgroundDocumentRequestHandler for FormatSampleHandler {
    super::define_document_uri!(params: &FormatSampleParams);

    /// the sample formatted, or `null` when the document is not open, is excluded from formatting
    /// or has invalid script metadata, or when the sample does not parse
    fn run_with_snapshot(
        snapshot: Self::Snapshot,
        _client: &Client,
        params: FormatSampleParams,
    ) -> Result<Option<String>> {
        let snapshot: DocumentSnapshot = match snapshot {
            Ok(snapshot) => snapshot,
            Err(uri) => {
                tracing::warn!(
                    "Returning no formatted sample because document `{uri}` isn't open."
                );
                return Ok(None);
            }
        };
        let query = snapshot.query();
        let project_settings = query.project_settings();
        let file_path = query.virtual_file_path();
        if is_document_excluded_for_formatting(
            &file_path,
            &project_settings.file_resolver,
            &project_settings.formatter,
            query.text_document_language_id(),
        ) {
            tracing::debug!(
                "Returning no formatted sample because {} is excluded from formatting.",
                file_path.display()
            );
            return Ok(None);
        }
        let settings = match query.settings() {
            Ok(settings) => settings,
            Err(diagnostic) => {
                tracing::warn!(
                    "Returning no formatted sample for {} due to invalid script metadata: {}",
                    file_path.display(),
                    diagnostic.concise_message()
                );
                return Ok(None);
            }
        };
        let sample = TextDocument::new(params.text, 0);
        let formatted = crate::format::format(
            &sample,
            query.source_type_for_format(),
            &settings.formatter,
            &file_path,
            snapshot.format_backend(),
        )
        .with_failure_code(lsp_server::ErrorCode::InternalError)?;
        Ok(match formatted {
            FormatResult::Formatted(formatted) if query.as_notebook().is_some() => {
                Some(keep_cell_trailing_newline(sample.contents(), &formatted).to_string())
            }
            FormatResult::Formatted(formatted) => Some(formatted),
            FormatResult::Unchanged => Some(sample.into_contents()),
            FormatResult::Unformattable => {
                tracing::debug!(
                    "Returning no formatted sample for {} because it could not be formatted.",
                    file_path.display()
                );
                None
            }
        })
    }
}
