//! One document of another language server, linted and formatted as this crate's server does it.

use std::sync::Arc;

use lsp_types::{self as types, Uri};
use ruff_formatter::IndentStyle;
use ruff_python_formatter::QuoteStyle;
use ruff_workspace::LineEnding;
use ruff_workspace::resolver::Project;
use rustc_hash::FxHashMap;

use crate::edit::{NotebookDocument, WorkspaceEditTracker};
use crate::format::FormatResult;
use crate::resolve::is_document_excluded_for_formatting;
use crate::server::api::requests;
use crate::server::{SupportedCodeAction, api};
use crate::session::{DocumentQuery, DocumentSnapshot, ResolvedClientCapabilities, RuffSettings};
use crate::{BY, PositionEncoding, TextDocument};

/// The text of an [`OpenDocument`].
pub enum DocumentText {
    /// A text document, in the language the client gave it.
    Text {
        contents: String,
        language: types::LanguageKind,
    },
    /// A notebook, as the client opened it with the current contents of its cells.
    Notebook {
        cells: Vec<types::NotebookCell>,
        contents: Vec<types::TextDocumentItem>,
        metadata: serde_json::Map<String, serde_json::Value>,
        /// The cell a request is about, or `None` for one about the whole notebook.
        selected: Option<Uri>,
    },
}

/// The client a document is open in: what it supports, and how it counts the characters of a line.
#[derive(Debug)]
pub struct DocumentClient {
    capabilities: Arc<ResolvedClientCapabilities>,
    encoding: PositionEncoding,
}

impl DocumentClient {
    pub fn new(capabilities: &types::ClientCapabilities, encoding: PositionEncoding) -> Self {
        Self {
            capabilities: Arc::new(ResolvedClientCapabilities::new(capabilities)),
            encoding,
        }
    }
}

/// A document open in a client, with the project whose settings it is linted and formatted with.
///
/// Its diagnostics and code actions are named after `by lint`. It reports no syntax errors, as the
/// server it belongs to does.
pub struct OpenDocument {
    snapshot: DocumentSnapshot,
}

impl OpenDocument {
    /// The document at `uri`, a notebook's own for a notebook. `version` is `None` for one no client
    /// has open.
    pub fn new(
        uri: Uri,
        version: Option<i32>,
        text: DocumentText,
        project: Arc<Project>,
        client: &DocumentClient,
    ) -> anyhow::Result<Self> {
        let settings = RuffSettings::of_project(project).into();
        let query = match text {
            DocumentText::Text { contents, language } => DocumentQuery::text(
                uri,
                TextDocument::new(contents, version.unwrap_or_default()).with_language_id(language),
                version,
                settings,
            ),
            DocumentText::Notebook {
                cells,
                contents,
                metadata,
                selected,
            } => DocumentQuery::Notebook {
                cell_uri: selected,
                file_uri: uri,
                notebook: NotebookDocument::new(
                    version.unwrap_or_default(),
                    cells,
                    metadata,
                    contents,
                )?
                .into(),
                settings,
            },
        };
        Ok(Self {
            snapshot: DocumentSnapshot::new(
                query,
                client.capabilities.clone(),
                client.encoding,
                &BY,
            ),
        })
    }

    /// The kinds of the code actions a document offers.
    pub fn code_action_kinds() -> impl Iterator<Item = types::CodeActionKind> {
        SupportedCodeAction::all().map(|action| action.to_kind(&BY))
    }

    /// The linter's diagnostics, by the document or the notebook cell they are in.
    pub fn diagnostics(&self) -> FxHashMap<Uri, Vec<types::Diagnostic>> {
        api::generate_diagnostics(&self.snapshot)
    }

    /// The fixes of the diagnostics given, and the actions on the whole document that are asked for.
    pub fn code_actions(
        &self,
        params: types::CodeActionParams,
    ) -> anyhow::Result<Vec<types::CodeActionResponse>> {
        Ok(requests::code_actions(&self.snapshot, params)
            .map_err(|error| error.error)?
            .unwrap_or_default())
    }

    /// Fills in the edit of an action that [`Self::code_actions`] left it out of.
    pub fn resolve_code_action(
        &self,
        action: types::CodeAction,
    ) -> Result<types::CodeAction, (lsp_server::ErrorCode, anyhow::Error)> {
        requests::resolve_code_action(&self.snapshot, action)
            .map_err(|error| (error.code, error.error))
    }

    /// The linter's safe fixes, made on top of `text`: the document's text with other changes made
    /// to it already, which are part of the edit too.
    pub fn fix_all_from(&self, text: String) -> anyhow::Result<types::WorkspaceEdit> {
        let mut tracker = WorkspaceEditTracker::new(self.snapshot.resolved_client_capabilities());
        tracker.set_fixes_for_document(
            requests::fix_all_edit_from(&self.snapshot, text)?,
            self.snapshot.query().edit_version(),
        )?;
        Ok(tracker.into_workspace_edit())
    }

    /// The edits that format the document, or the notebook cell that is selected.
    pub fn format(&self) -> anyhow::Result<Option<Vec<types::TextEdit>>> {
        if self.is_whole_notebook() {
            return Ok(None);
        }
        requests::format_document(&self.snapshot).map_err(|error| error.error)
    }

    /// [`Self::format`], for the lines of `range` alone.
    pub fn format_range(
        &self,
        range: types::Range,
    ) -> anyhow::Result<Option<Vec<types::TextEdit>>> {
        if self.is_whole_notebook() {
            return Ok(None);
        }
        requests::format_document_range(&self.snapshot, range).map_err(|error| error.error)
    }

    /// The documentation of the rule a suppression comment names at `position`.
    pub fn hover(&self, position: &types::TextDocumentPositionParams) -> Option<types::Hover> {
        if self.is_whole_notebook() {
            return None;
        }
        requests::hover(&self.snapshot, position)
    }

    /// The rule codes that can be written at `position`, or `None` anywhere but among the codes of
    /// a suppression comment.
    pub fn completions(
        &self,
        position: &types::TextDocumentPositionParams,
    ) -> Option<Vec<types::CompletionItem>> {
        requests::completions(&self.snapshot, position)
    }

    /// The settings the document is formatted with, or `None` where it isn't formatted.
    pub fn format_settings(&self) -> Option<FormatSettings> {
        if self.is_excluded_from_formatting() {
            return None;
        }
        let query = self.snapshot.query();
        let formatter = &query.settings().ok()?.formatter;
        Some(FormatSettings {
            line_length: formatter.line_width.value(),
            indent_width: formatter.indent_width.value(),
            indent_style: match formatter.indent_style {
                IndentStyle::Space => "space",
                IndentStyle::Tab => "tab",
            }
            .to_string(),
            quote_style: match formatter.quote_style {
                QuoteStyle::Double => "double",
                QuoteStyle::Single => "single",
                QuoteStyle::Preserve => "preserve",
            }
            .to_string(),
            line_ending: match formatter.line_ending {
                LineEnding::Auto => "auto",
                LineEnding::Lf => "lf",
                LineEnding::CrLf => "cr-lf",
                LineEnding::Native => "native",
            }
            .to_string(),
            configuration_file: query
                .project_settings()
                .path()
                .and_then(|path| Uri::from_file_path(path).ok()),
        })
    }

    /// `sample` formatted as the document would be, or `None` where the document is not formatted
    /// or the sample does not parse.
    pub fn format_sample(&self, sample: String) -> anyhow::Result<Option<String>> {
        let query = self.snapshot.query();
        let path = query.virtual_file_path();
        if self.is_excluded_from_formatting() {
            return Ok(None);
        }
        let Ok(settings) = query.settings() else {
            return Ok(None);
        };
        let sample = TextDocument::new(sample, 0);
        let formatted = crate::format::format(
            &sample,
            query.source_type_for_format(),
            &settings.formatter,
            &path,
            self.snapshot.format_backend(),
        )?;
        Ok(match formatted {
            FormatResult::Formatted(formatted) if query.as_notebook().is_some() => Some(
                requests::keep_cell_trailing_newline(sample.contents(), &formatted).to_string(),
            ),
            FormatResult::Formatted(formatted) => Some(formatted),
            FormatResult::Unchanged => Some(sample.into_contents()),
            FormatResult::Unformattable => None,
        })
    }

    fn is_excluded_from_formatting(&self) -> bool {
        let query = self.snapshot.query();
        let project = query.project_settings();
        is_document_excluded_for_formatting(
            &query.virtual_file_path(),
            &project.file_resolver,
            &project.formatter,
            query.text_document_language_id(),
        )
    }

    fn is_whole_notebook(&self) -> bool {
        self.snapshot.query().as_single_document().is_err()
    }
}

/// The settings a document is formatted with, as the configuration spells them.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormatSettings {
    /// `line-length`: the column a line is wrapped before.
    line_length: u16,
    /// `indent-width`: the columns one level of indentation takes.
    indent_width: u32,
    /// `indent-style`: `space` or `tab`.
    indent_style: String,
    /// `quote-style`: `double`, `single` or `preserve`.
    quote_style: String,
    /// `line-ending`: `auto`, `lf`, `cr-lf` or `native`.
    line_ending: String,
    /// The configuration file the settings were read from, `null` where they are the defaults.
    configuration_file: Option<Uri>,
}
