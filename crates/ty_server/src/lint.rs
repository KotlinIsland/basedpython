//! linting and formatting: what `by lint` and `by format` do, for the documents of a client
//!
//! the linter's own language server does the work, given one document at a time with the settings
//! of the project it is in

use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::sync::{Arc, Mutex, PoisonError};

use lsp_types::{ClientCapabilities, CodeActionKind, Diagnostic, LanguageKind, Uri};
use ruff_db::files::{File, FilePath};
use ruff_db::source::source_text;
use ruff_diagnostics::Applicability;
use ruff_server::{DocumentClient, DocumentText, OpenDocument};
use ruff_text_size::{Ranged, TextSize};
use ruff_workspace::resolver::Project;
use rustc_hash::FxHashMap;
use ty_ide::{fix_edits, linter_project};
use ty_project::{ProjectDatabase, SemanticDb as _, should_report_diagnostics};

use crate::PositionEncoding;
use crate::db::Db as _;
use crate::document::{LanguageId, NotebookDocument};
use crate::system::file_to_uri;

/// the kind of the action that makes every safe fix of a document, the linter's and the type
/// checker's
pub(crate) const FIX_ALL: CodeActionKind = CodeActionKind::new("source.fixAll.by");

/// what lints and formats the documents of one client
#[derive(Debug, Clone)]
pub(crate) struct Linter {
    client: Arc<DocumentClient>,
    known: Arc<Mutex<FxHashMap<Uri, Known>>>,
}

/// the diagnostics of a document, and what they were found for
#[derive(Debug)]
struct Known {
    /// a hash of everything of the document the diagnostics depend on
    content: u64,
    project: Arc<Project>,
    diagnostics: Arc<LintDiagnostics>,
}

/// the linter's diagnostics of a document
#[derive(Debug, Default)]
pub(crate) struct LintDiagnostics {
    /// the diagnostics, by the document or the notebook cell they are in
    by_document: FxHashMap<Uri, Vec<Diagnostic>>,
    /// a hash of the diagnostics, `None` where there are none
    hash: Option<u64>,
}

impl LintDiagnostics {
    fn new(by_document: FxHashMap<Uri, Vec<Diagnostic>>) -> Self {
        let mut found: Vec<_> = by_document
            .iter()
            .filter(|(_, diagnostics)| !diagnostics.is_empty())
            .collect();
        found.sort_by_key(|(uri, _)| uri.as_str());
        let hash = (!found.is_empty()).then(|| {
            let mut hasher = DefaultHasher::new();
            for (uri, diagnostics) in found {
                uri.as_str().hash(&mut hasher);
                serde_json::to_string(diagnostics)
                    .unwrap_or_default()
                    .hash(&mut hasher);
            }
            hasher.finish()
        });
        Self { by_document, hash }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.hash.is_none()
    }

    pub(crate) fn hash(&self) -> Option<u64> {
        self.hash
    }

    /// the diagnostics, with the document or the notebook cell they are in
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&Uri, &Vec<Diagnostic>)> {
        self.by_document.iter()
    }
}

impl Linter {
    pub(crate) fn new(capabilities: &ClientCapabilities, encoding: PositionEncoding) -> Self {
        let encoding = match encoding {
            PositionEncoding::UTF8 => ruff_server::PositionEncoding::UTF8,
            PositionEncoding::UTF16 => ruff_server::PositionEncoding::UTF16,
            PositionEncoding::UTF32 => ruff_server::PositionEncoding::UTF32,
        };
        Self {
            client: Arc::new(DocumentClient::new(capabilities, encoding)),
            known: Arc::default(),
        }
    }

    /// `file` for the linter and the formatter, `cell` selected where it is a notebook, or `None`
    /// for a file they leave alone
    pub(crate) fn document(
        &self,
        db: &ProjectDatabase,
        file: File,
        cell: Option<&Uri>,
    ) -> Option<OpenDocument> {
        self.document_in(db, file, cell, project_of(db, file)?)
    }

    fn document_in(
        &self,
        db: &ProjectDatabase,
        file: File,
        cell: Option<&Uri>,
        project: Arc<Project>,
    ) -> Option<OpenDocument> {
        let document = db.document(file);
        let (uri, version, text) =
            if let Some(notebook) = document.and_then(|document| document.as_notebook()) {
                let contents = notebook
                    .cell_uris()
                    .filter_map(|uri| {
                        let document = db.document_at_uri(uri)?.as_text()?;
                        Some(lsp_types::TextDocumentItem {
                            uri: uri.clone(),
                            language_id: LanguageKind::Python,
                            version: document.version(),
                            text: document.contents().to_string(),
                        })
                    })
                    .collect();
                let text = DocumentText::Notebook {
                    cells: notebook.to_lsp_cells(),
                    contents,
                    metadata: notebook.to_lsp_metadata(),
                    selected: cell.cloned(),
                };
                (notebook.uri().clone(), Some(notebook.version()), text)
            } else if let Some(text) = document.and_then(|document| document.as_text()) {
                let language = match text.language_id() {
                    LanguageId::Python => LanguageKind::Python,
                    LanguageId::BasedPython => LanguageKind::new("basedpython"),
                    LanguageId::DjangoTemplate => return None,
                    LanguageId::Other => LanguageKind::new("plaintext"),
                };
                let contents = text.contents().to_string();
                let content = DocumentText::Text { contents, language };
                (text.uri().clone(), Some(text.version()), content)
            } else {
                let source = source_text(db, file);
                // the cells of a notebook that isn't open have no addresses
                if source.is_notebook() || source.read_error().is_some() {
                    return None;
                }
                let text = DocumentText::Text {
                    contents: source.as_str().to_string(),
                    language: LanguageKind::new("plaintext"),
                };
                (file_to_uri(db, file)?, None, text)
            };
        OpenDocument::new(uri, version, text, project, &self.client)
            .inspect_err(|error| tracing::warn!("Failed to read a document to lint: {error:#}"))
            .ok()
    }

    /// the linter's diagnostics of `file`. there are none where the type checker reports nothing
    /// either, as for a closed file in a client that only wants those of open files
    pub(crate) fn diagnostics(&self, db: &ProjectDatabase, file: File) -> Arc<LintDiagnostics> {
        if !should_report_diagnostics(db, file) {
            return Arc::default();
        }
        let Some((project, uri)) = project_of(db, file).zip(file_to_uri(db, file)) else {
            return Arc::default();
        };
        let content = hash_of_content(db, file);

        if let Some(known) = self
            .known
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&uri)
            && known.content == content
            && Arc::ptr_eq(&known.project, &project)
        {
            return known.diagnostics.clone();
        }

        let diagnostics = Arc::new(
            self.document_in(db, file, None, project.clone())
                .map(|document| LintDiagnostics::new(document.diagnostics()))
                .unwrap_or_default(),
        );
        self.known
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                uri,
                Known {
                    content,
                    project,
                    diagnostics: diagnostics.clone(),
                },
            );
        diagnostics
    }

    /// forgets the diagnostics that are known: a file was added or removed, or changed on disk, and
    /// those of another can depend on it, as the order of its imports does on which modules are
    /// the project's
    pub(crate) fn files_changed(&self) {
        self.known
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

/// a hash of the text of `file` and of what the client says of it: the language decides how a
/// document that was never saved is read, and the diagnostics of a notebook are kept by its cells
fn hash_of_content(db: &ProjectDatabase, file: File) -> u64 {
    let mut hasher = DefaultHasher::new();
    source_text(db, file).as_str().hash(&mut hasher);
    if let Some(document) = db.document(file) {
        document.version().hash(&mut hasher);
        if let Some(text) = document.as_text() {
            std::mem::discriminant(&text.language_id()).hash(&mut hasher);
        }
        for uri in document
            .as_notebook()
            .into_iter()
            .flat_map(NotebookDocument::cell_uris)
        {
            uri.as_str().hash(&mut hasher);
            if let Some(text) = db.document_at_uri(uri).and_then(|cell| cell.as_text()) {
                text.contents().hash(&mut hasher);
            }
        }
    }
    hasher.finish()
}

/// the project `file` is linted and formatted in, `None` where it isn't
fn project_of(db: &ProjectDatabase, file: File) -> Option<Arc<Project>> {
    match file.path(db) {
        FilePath::System(path) => linter_project(db, Some(path)),
        FilePath::SystemVirtual(_) => linter_project(db, None),
        FilePath::Vendored(_) => None,
    }
}

/// the text of `file` with the type checker's safe fixes made to it. of two that overlap, the
/// first is made
pub(crate) fn text_with_checker_fixes(db: &ProjectDatabase, file: File) -> String {
    let source = source_text(db, file);
    let program_file = db.program_file(file);
    let mut fixes: Vec<_> = db
        .check_file(file)
        .iter()
        .filter(|diagnostic| {
            diagnostic.has_applicable_fix(Applicability::Safe)
                && diagnostic
                    .primary_span()
                    .is_some_and(|span| span.expect_ty_file() == file)
        })
        .filter_map(|diagnostic| {
            let mut edits = fix_edits(db, program_file, diagnostic)?;
            edits.sort_by_key(Ranged::start);
            Some(edits)
        })
        .filter(|edits| !edits.is_empty())
        .collect();
    fixes.sort_by_key(|edits| edits.first().map(Ranged::start));

    let source = source.as_str();
    let mut fixed = String::with_capacity(source.len());
    let mut made: Vec<ruff_diagnostics::Edit> = Vec::new();
    let mut end = TextSize::default();
    for edits in fixes {
        // two fixes can both add the same import
        let edits: Vec<_> = edits
            .into_iter()
            .filter(|edit| !made.contains(edit))
            .collect();
        if edits
            .first()
            .is_some_and(|edit| !made.is_empty() && edit.start() <= end)
        {
            continue;
        }
        for edit in edits {
            fixed.push_str(&source[end.to_usize()..edit.start().to_usize()]);
            fixed.push_str(edit.content().unwrap_or_default());
            end = edit.end();
            made.push(edit);
        }
    }
    fixed.push_str(&source[end.to_usize()..]);
    fixed
}
