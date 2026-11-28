use std::borrow::Cow;

use lsp_types::{CodeLens, CodeLensParams, CodeLensRequest, Uri};
use ruff_db::files::FileRange;
use ty_ide::{
    DjangoLensAction, autouse_lenses, django_manage_script, django_python_code_lenses,
    django_template_code_lenses,
};
use ty_project::{ProjectDatabase, SemanticDb as _};

use crate::document::{FileRangeExt, ToRangeExt};
use crate::server::api::requests::execute_command::manage_command;
use crate::server::api::traits::{
    BackgroundDocumentRequestHandler, RequestHandler, RetriableRequestHandler,
};
use crate::session::DocumentSnapshot;
use crate::session::client::Client;

/// The command a navigating lens asks the client to run.
///
/// LSP has no navigation command of its own, so a lens that goes somewhere has to
/// name one the client already knows. This is the identifier VS Code registers and
/// that the editors emulating its lenses — and rust-analyzer's, which is where the
/// convention comes from — recognise. Its arguments are the document the lens is
/// in, the position it sits at, and the locations to offer.
const SHOW_REFERENCES_COMMAND: &str = "editor.action.showReferences";

pub(crate) struct CodeLensRequestHandler;

impl RequestHandler for CodeLensRequestHandler {
    type RequestType = CodeLensRequest;
}

impl BackgroundDocumentRequestHandler for CodeLensRequestHandler {
    fn document_uri(params: &CodeLensParams) -> Cow<'_, Uri> {
        Cow::Borrowed(&params.text_document.uri)
    }

    fn run_with_snapshot(
        db: &ProjectDatabase,
        snapshot: &DocumentSnapshot,
        _client: &Client,
        _params: CodeLensParams,
    ) -> crate::server::Result<Option<Vec<CodeLens>>> {
        if snapshot
            .workspace_settings()
            .is_language_services_disabled()
        {
            return Ok(None);
        }

        let Some(file) = snapshot.document().to_notebook_or_file(db) else {
            return Ok(None);
        };

        let lenses = if snapshot.is_django_template() {
            django_template_code_lenses(db, file)
        } else {
            django_python_code_lenses(db, file)
        };

        let uri = snapshot.document().uri().clone();
        // a run lens names the `manage.py` it was offered for, since the session may hold another
        // project with a `manage.py` of its own
        let manage = django_manage_script(db)
            .and_then(|manage| Some(manage.path(db).as_system_path()?.to_path_buf()));

        let mut lenses: Vec<CodeLens> = lenses
            .into_iter()
            .filter_map(|lens| {
                let range = lens
                    .range
                    .to_lsp_range(db, file, snapshot.encoding())?
                    .local_range();

                let command = match lens.action {
                    DjangoLensAction::Run(arguments) => manage_command(
                        lens.title,
                        manage.as_deref()?,
                        arguments.into_iter().map(String::from).collect(),
                    ),
                    DjangoLensAction::Navigate(targets) => {
                        let locations: Vec<lsp_types::Location> = targets
                            .into_iter()
                            .filter_map(|target| {
                                FileRange::new(target.file, target.range)
                                    .to_lsp_range(db, snapshot.encoding())?
                                    .to_location()
                            })
                            .collect();

                        show_references(lens.title, &uri, range, &locations)?
                    }
                };

                Some(CodeLens {
                    range,
                    command: Some(command),
                    data: None,
                })
            })
            .collect();

        if !snapshot.is_django_template() {
            lenses.extend(
                autouse_lenses(db, db.program_file(file))
                    .into_iter()
                    .filter_map(|lens| {
                        let range = lens
                            .range
                            .to_lsp_range(db, file, snapshot.encoding())?
                            .local_range();
                        let locations: Vec<lsp_types::Location> = lens
                            .fixtures
                            .iter()
                            .filter_map(|target| {
                                FileRange::new(target.file, target.range)
                                    .to_lsp_range(db, snapshot.encoding())?
                                    .to_location()
                            })
                            .collect();
                        Some(CodeLens {
                            range,
                            command: Some(show_references(lens.title(), &uri, range, &locations)?),
                            data: None,
                        })
                    }),
            );
        }

        if lenses.is_empty() {
            Ok(None)
        } else {
            Ok(Some(lenses))
        }
    }
}

/// the command of a lens at `range` in the document `uri` that goes to `locations`, or `None` when
/// there is nowhere to go: a lens that would navigate nowhere is worse than no lens
fn show_references(
    title: String,
    uri: &Uri,
    range: lsp_types::Range,
    locations: &[lsp_types::Location],
) -> Option<lsp_types::Command> {
    if locations.is_empty() {
        return None;
    }
    Some(lsp_types::Command {
        title,
        command: SHOW_REFERENCES_COMMAND.to_string(),
        tooltip: None,
        arguments: Some(vec![
            serde_json::to_value(uri).ok()?,
            serde_json::to_value(range.start).ok()?,
            serde_json::to_value(locations).ok()?,
        ]),
    })
}

impl RetriableRequestHandler for CodeLensRequestHandler {}
