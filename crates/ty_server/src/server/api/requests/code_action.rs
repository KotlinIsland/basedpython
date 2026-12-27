use std::borrow::Cow;
use std::collections::HashMap;

use lsp_types::{self as types, Code, CodeActionRequest, CodeActionResponse, TextEdit, Uri};
use ruff_text_size::Ranged;
use ty_ide::{FileEdit, RefactorKind, code_actions, optimize_imports, refactors};
use ty_project::{ProjectDatabase, SemanticDb as _};
use types::CodeActionKind;

use crate::db::Db;
use crate::document::{LanguageId, RangeExt, ToRangeExt};
use crate::server::Result;
use crate::server::api::RequestHandler;
use crate::server::api::diagnostics::DiagnosticData;
use crate::server::api::requests::api_lock::{STALE_API_LOCK, is_api_lock, regenerate_api_lock};
use crate::server::api::requests::execute_command::add_dependency_command;

use crate::lint::{FIX_ALL, text_with_checker_fixes};
use crate::server::api::LSPResult;
use crate::server::api::traits::{BackgroundDocumentRequestHandler, RetriableRequestHandler};
use crate::session::DocumentSnapshot;
use crate::session::client::Client;
use crate::{DIAGNOSTIC_NAME, PositionEncoding};
use lsp_server::ErrorCode;
use ruff_db::files::File;

/// the kind of the action that sorts a basedpython file's imports and removes the ones nothing
/// uses
pub(crate) const OPTIMIZE_IMPORTS: CodeActionKind =
    CodeActionKind::new("source.optimizeImports.by");

pub(crate) struct CodeActionRequestHandler;

impl RequestHandler for CodeActionRequestHandler {
    type RequestType = CodeActionRequest;
}

impl BackgroundDocumentRequestHandler for CodeActionRequestHandler {
    fn document_uri(params: &types::CodeActionParams) -> Cow<'_, Uri> {
        Cow::Borrowed(&params.text_document.uri)
    }

    fn run_with_snapshot(
        db: &ProjectDatabase,
        snapshot: &DocumentSnapshot,
        _client: &Client,
        params: types::CodeActionParams,
    ) -> Result<Option<Vec<CodeActionResponse>>> {
        let diagnostics = params.context.diagnostics.clone();
        let only = params.context.only.clone();
        let invoked = params.context.trigger_kind == Some(types::CodeActionTriggerKind::Invoked);

        if let Some(path) = snapshot.document().notebook_or_file_path().as_system()
            && is_api_lock(db, path)
        {
            return Ok(api_lock_actions(
                db,
                snapshot,
                diagnostics,
                &params.range,
                only.as_deref(),
            ));
        }

        let Some(file) = snapshot.document().to_notebook_or_file(db) else {
            return Ok(None);
        };
        let program_file = db.program_file(file);
        let mut actions = lint_actions(db, snapshot, file, params.clone())?;

        // a client that narrowed the request to kinds a quick fix is not one of is asking for no
        // quick fixes, and the same holds of the refactorings below
        let quick_fixes_wanted = is_requested(only.as_deref(), &CodeActionKind::QuickFix);

        for mut diagnostic in diagnostics
            .into_iter()
            .filter(|_| quick_fixes_wanted)
            .filter(|diagnostic| {
                diagnostic.source.as_deref() == Some(DIAGNOSTIC_NAME)
                    && range_intersect(&diagnostic.range, &params.range)
            })
        {
            let mut diagnostic_id = match &diagnostic.code {
                Some(Code::String(diagnostic_id)) => Some(Cow::Borrowed(diagnostic_id)),
                _ => None,
            };

            // If the diagnostic includes fixes, offer those up as options.
            if let Some(data) = diagnostic.data.take() {
                let data: DiagnosticData = match serde_json::from_value(data) {
                    Ok(data) => data,
                    Err(err) => {
                        tracing::warn!("Failed to deserialize diagnostic data: {err}");
                        continue;
                    }
                };

                if let Some(full) = data.full {
                    diagnostic_id = Some(Cow::Owned(full.diagnostic_id));
                }

                if let Some(fix) = data.fix {
                    actions.push(CodeActionResponse::CodeAction(lsp_types::CodeAction {
                        title: fix.fix_title,
                        kind: Some(CodeActionKind::QuickFix),
                        diagnostics: Some(vec![diagnostic.clone()]),
                        edit: Some(lsp_types::WorkspaceEdit {
                            changes: Some(fix.edits),
                            document_changes: None,
                            change_annotations: None,
                        }),
                        is_preferred: Some(fix.preferred),
                        command: None,
                        disabled: None,
                        data: None,
                        tags: None,
                    }));
                }
            }

            // Try to find other applicable actions.
            //
            // This is only for actions that are messy to compute at the time of the diagnostic.
            // For instance, suggesting imports requires finding symbols for the entire project,
            // which is dubious when you're in the middle of resolving symbols.
            let uri = snapshot.document().uri();
            let encoding = snapshot.encoding();
            if let Some(diagnostic_id) = diagnostic_id
                && let Some(range) = diagnostic.range.to_text_range(db, file, uri, encoding)
            {
                for action in code_actions(
                    db,
                    program_file,
                    range,
                    &diagnostic_id,
                    snapshot.is_django_template(),
                ) {
                    // an action that creates a file cannot be written as a text
                    // edit, so it goes through the resource-operation form
                    let document_changes = action.create.as_ref().and_then(|path| {
                        let uri = Uri::from_file_path(path.as_std_path()).ok()?;
                        Some(vec![lsp_types::DocumentChange::CreateFile(
                            lsp_types::CreateFile {
                                uri,
                                options: None,
                                annotation_id: None,
                            },
                        )])
                    });

                    let data = QuickFixData::of(&action);

                    // an action that installs something reaches past the files
                    // the editor can edit, so it asks the server to run the
                    // command instead. the client runs a command after the edit
                    // of the same action, so an action may carry both
                    let command = action
                        .add_dependency
                        .as_ref()
                        .map(|add| add_dependency_command(&action.title, add));

                    let changes = document_changes
                        .is_none()
                        .then(|| to_lsp_edits(db, encoding, action.edits))
                        .flatten();

                    // an action that only runs a command changes no file itself,
                    // and an empty edit is not something to hand a client
                    let edit = (changes.is_some() || document_changes.is_some()).then_some(
                        lsp_types::WorkspaceEdit {
                            changes,
                            document_changes,
                            change_annotations: None,
                        },
                    );

                    actions.push(CodeActionResponse::CodeAction(lsp_types::CodeAction {
                        title: action.title.clone(),
                        kind: Some(CodeActionKind::QuickFix),
                        diagnostics: Some(vec![diagnostic.clone()]),
                        edit,
                        is_preferred: Some(action.preferred),
                        command,
                        disabled: None,
                        data,
                        tags: None,
                    }));
                }
            }
        }

        // asked for before anything is worked out, because answering for one refactoring costs
        // computing its rewrite: a client narrowing to `quickfix` must not pay for seven
        let automatic =
            params.context.trigger_kind == Some(types::CodeActionTriggerKind::Automatic);
        let wanted: Vec<ty_ide::RefactorKind> = RefactorKind::ALL
            .iter()
            .copied()
            .filter(|kind| {
                !(automatic && kind.reads_the_whole_project())
                    && is_requested(
                        only.as_deref(),
                        &CodeActionKind::new(kind.code_action_kind()),
                    )
            })
            .collect();
        if !wanted.is_empty()
            && !snapshot.is_django_template()
            && let Some(range) =
                params
                    .range
                    .to_text_range(db, file, snapshot.document().uri(), snapshot.encoding())
        {
            // a client asking for refactorings by kind, on purpose, is asking what it can extract
            // around a caret too; one asking while the caret moves would be offered every
            // expression the caret is in
            let around_caret = invoked && only.is_some();
            for offer in refactors(db, program_file, range, &wanted, around_caret) {
                let kind = CodeActionKind::new(offer.kind.code_action_kind());
                let offered_for = if offer.range == range {
                    Some(params.range)
                } else {
                    offer
                        .range
                        .to_lsp_range(db, program_file.file(db), snapshot.encoding())
                        .map(|range| range.local_range())
                };
                let Some(offered_for) = offered_for else {
                    continue;
                };
                // an action about another range than the one asked about says which
                let elsewhere = offered_for != params.range;
                let action = match offer.availability {
                    Ok(edits) => Some(refactor_action(
                        db,
                        snapshot,
                        offer.kind,
                        offer.title,
                        edits,
                        offered_for,
                        elsewhere,
                    )),
                    // a refactoring that cannot be applied is only worth showing to a
                    // user who asked for refactorings, who is owed the reason
                    Err(reason) if invoked => Some(lsp_types::CodeAction {
                        title: offer.title,
                        kind: Some(kind),
                        disabled: Some(types::CodeActionDisabled { reason }),
                        data: elsewhere
                            .then(|| {
                                serde_json::to_value(RefactorData::new(
                                    snapshot,
                                    offer.kind,
                                    offered_for,
                                ))
                                .ok()
                            })
                            .flatten(),
                        ..lsp_types::CodeAction::default()
                    }),
                    Err(_) => None,
                };
                actions.extend(action.map(CodeActionResponse::CodeAction));
            }
        }

        // only for a client that names the kind, or `source` above it: it is what an editor's own
        // *Optimize imports* runs, and what one runs on save, not a fix for the code at the range
        if only.is_some()
            && is_requested(only.as_deref(), &OPTIMIZE_IMPORTS)
            && !snapshot.is_django_template()
            && let Some(edit) = optimize_imports(db, program_file)
        {
            let edits = vec![FileEdit { file, edit }];
            actions.push(CodeActionResponse::CodeAction(lsp_types::CodeAction {
                title: "Optimize imports".to_string(),
                kind: Some(OPTIMIZE_IMPORTS),
                edit: Some(lsp_types::WorkspaceEdit {
                    changes: to_lsp_edits(db, snapshot.encoding(), edits),
                    ..lsp_types::WorkspaceEdit::default()
                }),
                ..lsp_types::CodeAction::default()
            }));
        }

        if actions.is_empty() {
            Ok(None)
        } else {
            Ok(Some(actions))
        }
    }
}

/// the linter's actions: its quick fixes, and those that sort imports, format and fix the whole
/// document
fn lint_actions(
    db: &ProjectDatabase,
    snapshot: &DocumentSnapshot,
    file: File,
    params: types::CodeActionParams,
) -> Result<Vec<CodeActionResponse>> {
    let only = params.context.only.clone();
    let fix_all_wanted = is_requested(only.as_deref(), &FIX_ALL);
    let lints = snapshot.linter().is_some();
    let mut actions = snapshot
        .document_for(snapshot.linter_or_formatter(), db)
        .map(|document| document.code_actions(params))
        .transpose()
        .unwrap_or_else(|error| {
            // the type checker's actions are still offered
            tracing::warn!("Failed to collect the linter's actions: {error:#}");
            None
        })
        .unwrap_or_default();

    let is_basedpython = file.source_type(db).is_basedpython();
    actions.retain(|action| {
        let CodeActionResponse::CodeAction(action) = action else {
            return true;
        };
        let Some(kind) = action.kind.as_ref().map(CodeActionKind::as_str) else {
            return true;
        };
        // the type checker knows better which imports of a basedpython file are used
        !(is_basedpython && kind == OPTIMIZE_IMPORTS.as_str())
            && is_lint_action_enabled(snapshot, kind)
            // it is offered below, with the type checker's fixes
            && kind != FIX_ALL.as_str()
    });

    if fix_all_wanted && !snapshot.document().is_cell() && !snapshot.is_django_template() && lints {
        let deferred = snapshot
            .resolved_client_capabilities()
            .supports_code_action_edit_resolve();
        // a file left out of the project, or one that isn't python, has no fix to offer
        let is_offered = db
            .document(file)
            .and_then(|document| document.as_text())
            .is_none_or(|text| text.language_id() != LanguageId::Other)
            && snapshot.document_for(snapshot.linter(), db).is_some();
        let edit = if deferred || !is_offered {
            None
        } else {
            fix_all_edit(db, snapshot, file)?
        };
        if is_offered {
            actions.push(CodeActionResponse::CodeAction(types::CodeAction {
                title: "Fix all auto-fixable problems".to_string(),
                kind: Some(FIX_ALL),
                edit,
                data: deferred
                    .then(|| serde_json::to_value(snapshot.document().uri()).ok())
                    .flatten(),
                ..types::CodeAction::default()
            }));
        }
    }
    Ok(actions)
}

/// whether the client left on what an action of the linter's of `kind` does. sorting imports and
/// removing unused ones is a command of its own, there while either linting or formatting is on
pub(super) fn is_lint_action_enabled(snapshot: &DocumentSnapshot, kind: &str) -> bool {
    let source_action = kind
        .strip_prefix("notebook.")
        .unwrap_or(kind)
        .strip_prefix("source.");
    let formats = source_action.is_some_and(|action| action.starts_with("formatAnd"));
    let fixes = source_action.is_none_or(|action| action.starts_with("fixAll"));
    (!formats || snapshot.formatter().is_some()) && (!fixes || snapshot.linter().is_some())
}

/// the edit that makes every safe fix of the document, the type checker's and then the linter's,
/// or `None` for a document the linter leaves alone
pub(super) fn fix_all_edit(
    db: &ProjectDatabase,
    snapshot: &DocumentSnapshot,
    file: File,
) -> Result<Option<types::WorkspaceEdit>> {
    snapshot
        .document_for(snapshot.linter(), db)
        .map(|document| document.fix_all_from(text_with_checker_fixes(db, file)))
        .transpose()
        .with_failure_code(ErrorCode::InternalError)
}

/// The edits of an action, in the files they belong to, or `None` if it has none.
///
/// An action can change a file other than the one its diagnostic is in — adding a
/// missing dependency edits `pyproject.toml` — so each edit carries its own file
/// rather than being resolved against the diagnostic's.
pub(crate) fn to_lsp_edits(
    db: &dyn Db,
    encoding: PositionEncoding,
    edits: Vec<FileEdit>,
) -> Option<HashMap<Uri, Vec<TextEdit>>> {
    let mut lsp_edits: HashMap<Uri, Vec<lsp_types::TextEdit>> = HashMap::new();

    for FileEdit { file, edit } in edits {
        let location = edit
            .range()
            .to_lsp_range(db, file, encoding)?
            .to_location()?;

        lsp_edits
            .entry(location.uri)
            .or_default()
            .push(lsp_types::TextEdit {
                range: location.range,
                new_text: edit.content().unwrap_or_default().to_string(),
            });
    }

    (!lsp_edits.is_empty()).then_some(lsp_edits)
}

/// The code action for a refactoring that applies.
///
/// A client that can resolve an action's edit is sent the action without one, carrying what
/// `codeAction/resolve` needs to spell it again; any other client is sent `edits` up front. That
/// saves serialising a rewrite nobody chose, not working it out — the rewrite in hand is how this
/// refactoring was known to apply at all. an action about another range than the one asked
/// about — an extraction offered around a caret — carries its [`RefactorData`] either way, for
/// its `range` to tell a client which expression it extracts
fn refactor_action(
    db: &ProjectDatabase,
    snapshot: &DocumentSnapshot,
    kind: ty_ide::RefactorKind,
    title: String,
    edits: Vec<FileEdit>,
    lsp_range: types::Range,
    elsewhere: bool,
) -> lsp_types::CodeAction {
    let resolvable = snapshot
        .resolved_client_capabilities()
        .supports_code_action_edit_resolve();
    lsp_types::CodeAction {
        title,
        kind: Some(CodeActionKind::new(kind.code_action_kind())),
        edit: (!resolvable).then(|| lsp_types::WorkspaceEdit {
            changes: to_lsp_edits(db, snapshot.encoding(), edits),
            ..lsp_types::WorkspaceEdit::default()
        }),
        data: (resolvable || elsewhere)
            .then(|| serde_json::to_value(RefactorData::new(snapshot, kind, lsp_range)).ok())
            .flatten(),
        ..lsp_types::CodeAction::default()
    }
}

/// What a refactoring's code action carries for `codeAction/resolve` to compute
/// its edit: the refactoring, and the document and range it was offered for.
///
/// `range` is the range the refactoring is about: the range the client asked about, or, for
/// an extraction offered around a caret, the expression it extracts
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct RefactorData {
    pub(crate) uri: Uri,
    /// The document version the refactoring was offered against. An edit
    /// computed against any other version would land on the wrong text.
    pub(crate) version: crate::document::DocumentVersion,
    pub(crate) refactor: String,
    pub(crate) range: types::Range,
    /// set when the action is resolved, for a refactoring that makes up a name, the new
    /// function's or variable's: where the name is in the document once the action's edit is
    /// applied, at the place the rewritten code uses it, for an editor to start renaming it there
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rename: Option<types::Location>,
}

impl RefactorData {
    fn new(snapshot: &DocumentSnapshot, kind: ty_ide::RefactorKind, range: types::Range) -> Self {
        Self {
            uri: snapshot.document().uri().clone(),
            version: snapshot.document().version(),
            refactor: kind.id().to_string(),
            range,
            rename: None,
        }
    }
}

/// What a quick fix's `data` tells a client about it, beyond what the protocol's own
/// fields can say.
///
/// `isPreferred` cannot say that a fix may be applied without asking: every import
/// that resolves a name is preferred, since each one properly addresses the
/// diagnostic, and a client's "auto fix" still asks which when there are several.
/// `unambiguousImport` is the narrower claim an editor needs before it adds an
/// import as the user types: this is the only import that resolves the name.
///
/// Sent only on a fix that has something to say, and never on one that is resolved:
/// a quick fix always carries its edit, so a client has no `codeAction/resolve` to
/// send it back in.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct QuickFixData {
    unambiguous_import: bool,
}

impl QuickFixData {
    fn of(action: &ty_ide::QuickFix) -> Option<serde_json::Value> {
        if !action.unambiguous_import {
            return None;
        }
        serde_json::to_value(QuickFixData {
            unambiguous_import: true,
        })
        .ok()
    }
}

/// Whether a client that asked only for `only` wants actions of `kind`: a
/// requested kind covers itself and every kind nested under it.
fn is_requested(only: Option<&[CodeActionKind]>, kind: &CodeActionKind) -> bool {
    let Some(only) = only else {
        return true;
    };
    let kind = kind.to_string();
    only.iter().any(|requested| {
        let requested = requested.to_string();
        kind == requested || kind.starts_with(&format!("{requested}."))
    })
}

fn range_intersect(range: &lsp_types::Range, other: &lsp_types::Range) -> bool {
    let start = range.start.max(other.start);
    let end = range.end.min(other.end);
    end >= start
}

/// the quick fix that regenerates the project's stale `api.lock`, for the diagnostic that says
/// it is stale
fn api_lock_actions(
    db: &ProjectDatabase,
    snapshot: &DocumentSnapshot,
    diagnostics: Vec<types::Diagnostic>,
    range: &types::Range,
    only: Option<&[CodeActionKind]>,
) -> Option<Vec<CodeActionResponse>> {
    if !is_requested(only, &CodeActionKind::QuickFix) {
        return None;
    }
    let stale: Vec<types::Diagnostic> = diagnostics
        .into_iter()
        .filter(|diagnostic| {
            diagnostic.source.as_deref() == Some(DIAGNOSTIC_NAME)
                && diagnostic.code == Some(Code::String(STALE_API_LOCK.to_string()))
                && range_intersect(&diagnostic.range, range)
        })
        .collect();
    if stale.is_empty() {
        return None;
    }
    let (title, edit) = regenerate_api_lock(db, snapshot.encoding())?;
    Some(vec![CodeActionResponse::CodeAction(
        lsp_types::CodeAction {
            title: title.to_string(),
            kind: Some(CodeActionKind::QuickFix),
            diagnostics: Some(stale),
            edit: Some(lsp_types::WorkspaceEdit {
                changes: Some(HashMap::from([(
                    snapshot.document().uri().clone(),
                    vec![edit],
                )])),
                document_changes: None,
                change_annotations: None,
            }),
            is_preferred: Some(true),
            command: None,
            disabled: None,
            data: None,
            tags: None,
        },
    )])
}

impl RetriableRequestHandler for CodeActionRequestHandler {}

#[cfg(test)]
mod tests {
    use super::is_requested;
    use lsp_types::CodeActionKind;
    use ty_ide::RefactorKind;

    fn only(kinds: &[&'static str]) -> Vec<CodeActionKind> {
        kinds.iter().map(|kind| CodeActionKind::new(kind)).collect()
    }

    /// A client that sent no `only` asked for everything.
    #[test]
    fn without_only_every_kind_is_wanted() {
        assert!(is_requested(None, &CodeActionKind::QuickFix));
        for kind in RefactorKind::ALL {
            assert!(is_requested(
                None,
                &CodeActionKind::new(kind.code_action_kind())
            ));
        }
    }

    /// A requested kind covers the kinds nested under it, which is how a client asks for every
    /// refactoring without naming each one.
    #[test]
    fn a_requested_kind_covers_what_is_nested_under_it() {
        let refactor = only(&["refactor"]);
        for kind in RefactorKind::ALL {
            assert!(is_requested(
                Some(&refactor),
                &CodeActionKind::new(kind.code_action_kind())
            ));
        }
        assert!(is_requested(
            Some(&only(&["refactor.extract"])),
            &CodeActionKind::new(RefactorKind::ExtractVariable.code_action_kind())
        ));
    }

    /// The narrowing runs both ways: the quick fixes are skipped for a client that asked only for
    /// refactorings, and every refactoring for one that asked only for quick fixes.
    #[test]
    fn a_narrowed_request_excludes_the_other_kinds() {
        assert!(!is_requested(
            Some(&only(&["refactor"])),
            &CodeActionKind::QuickFix
        ));
        let quick_fix = only(&["quickfix"]);
        for kind in RefactorKind::ALL {
            assert!(!is_requested(
                Some(&quick_fix),
                &CodeActionKind::new(kind.code_action_kind())
            ));
        }
    }

    /// A kind is not covered by one nested *under* it: `quickfix` is not a `quickfix.foo`.
    #[test]
    fn a_kind_is_not_covered_by_a_narrower_one() {
        assert!(!is_requested(
            Some(&only(&["quickfix.foo"])),
            &CodeActionKind::QuickFix
        ));
        assert!(!is_requested(
            Some(&only(&["refactor.extract"])),
            &CodeActionKind::new(RefactorKind::InlineVariable.code_action_kind())
        ));
    }
}
