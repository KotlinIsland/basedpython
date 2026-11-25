use std::collections::HashMap;

use lsp_types::{
    FileRename as LspFileRename, RenameFilesParams, TextEdit, Uri, WillRenameFilesRequest,
    WorkspaceEdit,
};
use ruff_db::files::FileRange;
use ruff_db::system::{SystemPath, SystemPathBuf};
use ruff_python_ast::PySourceType;
use ruff_text_size::Ranged;
use ty_ide::{FileMove, FileRename, RangedValue, module_rename_edits, will_rename_files};

use crate::document::extend_lsp_edits;
use crate::server::api::traits::{
    BackgroundRequestHandler, RequestHandler, RetriableRequestHandler,
};
use crate::session::client::Client;
use crate::session::{Session, SessionSnapshot};

/// `workspace/willRenameFiles` — the edits that keep imports working across a rename the editor is
/// about to perform, for module files and package directories.
///
/// The client asks *before* it moves anything, applies whatever comes back, and only then does the
/// move. That ordering is what makes the answer computable at all: the old path still holds the
/// file, so the module it is today can be resolved, while the new path is just a path — see
/// [`ty_module_resolver::path_to_module_name`].
///
/// A rename that changes no module's name — a `README.md`, a directory no search path covers —
/// answers `None` rather than an empty edit, which is what tells the client to get on with the move
/// without showing the user an empty preview.
pub(crate) struct WillRenameFilesRequestHandler;

impl RequestHandler for WillRenameFilesRequestHandler {
    type RequestType = WillRenameFilesRequest;
}

impl BackgroundRequestHandler for WillRenameFilesRequestHandler {
    fn prepare_params(session: &Session, params: &mut RenameFilesParams) {
        params.files.retain(|rename| {
            let Some(old_path) = file_uri_to_path(&rename.old_uri) else {
                return false;
            };

            session.allows_file_rename_edits(&old_path)
        });
    }

    fn run(
        snapshot: &SessionSnapshot,
        _client: &Client,
        params: RenameFilesParams,
    ) -> crate::server::Result<Option<WorkspaceEdit>> {
        let mut renames = Vec::new();
        let mut moves = Vec::new();
        for rename in params.files.iter().filter_map(prepare_rename) {
            if stays_in_its_directory(&rename) {
                renames.push(rename);
            } else {
                moves.push(FileMove {
                    old_path: rename.old_path,
                    new_path: rename.new_path,
                });
            }
        }

        if renames.is_empty() && moves.is_empty() {
            return Ok(None);
        }

        let mut changes = HashMap::new();

        // Every project, because a rename in one workspace folder can move a module that another
        // folder imports; a project the paths have nothing to do with contributes nothing, since
        // the paths resolve to no module of its.
        for db in snapshot.projects() {
            let result = will_rename_files(db, &renames);
            extend_lsp_edits(db, snapshot.position_encoding(), result, &mut changes);

            let result = module_rename_edits(db, &moves);
            for skipped in &result.skipped {
                // Not an error: the rename can still go ahead, and this is the one import the user
                // will have to look at themselves. Logged with its location so that "which line?"
                // has an answer that does not involve searching the project.
                tracing::info!(
                    "willRenameFiles: leaving an import in {} alone ({:?}); it would need a \
                     different statement to name the module's new home",
                    skipped.file.path(db),
                    skipped.reason,
                );
            }
            let edits = result.edits.into_iter().map(|file_edit| RangedValue {
                range: FileRange::new(file_edit.file, file_edit.edit.range()),
                value: file_edit.edit.content().unwrap_or_default().to_string(),
            });
            extend_lsp_edits(db, snapshot.position_encoding(), edits, &mut changes);
        }

        // Different projects can propose conflicting edits for the same file, so normalize only
        // after collecting every project's results.
        normalize_lsp_edits(&mut changes);

        Ok((!changes.is_empty()).then(|| WorkspaceEdit::new(Some(changes), None, None)))
    }
}

impl RetriableRequestHandler for WillRenameFilesRequestHandler {
    /// A rename is a one-shot gesture the user is waiting on, and the client is holding the file
    /// move until it answers. Retrying on a database change is the right trade here for the same
    /// reason it is for the other whole-project requests: the alternative is telling the editor to
    /// go ahead with a rename this never got to check.
    const RETRY_ON_CANCELLATION: bool = true;
}

/// Whether [`will_rename_files`] answers `rename`, rather than [`module_rename_edits`].
///
/// `will_rename_files` follows a renamed module through every reference the type checker resolves
/// to it, but only for a rename that keeps the module's parent package — a file or package
/// directory renamed within its own directory — and only for `.py` and `.pyi` modules. A move into
/// another directory, and a rename of a basedpython (`.by`, `.byi`) module, is answered by
/// `module_rename_edits`, which rewrites the imports a move leaves pointing at the old name.
fn stays_in_its_directory(rename: &FileRename) -> bool {
    let is_basedpython = |path: &SystemPath| {
        path.extension()
            .and_then(PySourceType::try_from_extension)
            .is_some_and(PySourceType::is_basedpython)
    };

    rename.old_path.parent() == rename.new_path.parent()
        && !is_basedpython(&rename.old_path)
        && !is_basedpython(&rename.new_path)
}

/// Converts an LSP rename request into our internal representation of the same.
fn prepare_rename(rename: &LspFileRename) -> Option<FileRename> {
    let old_path = file_uri_to_path(&rename.old_uri)?;
    let new_path = file_uri_to_path(&rename.new_uri)?;
    Some(FileRename { old_path, new_path })
}

/// Deduplicates edits and drops files with overlapping edits.
fn normalize_lsp_edits(changes: &mut HashMap<Uri, Vec<TextEdit>>) {
    changes.retain(|_, edits| {
        edits.sort_unstable_by(|left, right| {
            left.range
                .cmp(&right.range)
                .then_with(|| left.new_text.cmp(&right.new_text))
        });
        edits.dedup();

        !edits.is_empty()
            && !edits
                .windows(2)
                .any(|pair| pair[1].range.start < pair[0].range.end)
    });
}

/// The path a `file:` URI names, or nothing for a URI that is not one.
///
/// A client may send `untitled:` for a buffer that has never been saved, which cannot be a module
/// and cannot be moved; those are dropped rather than refused, so a mixed rename still gets the
/// edits for the files that do exist.
fn file_uri_to_path(uri: &Uri) -> Option<SystemPathBuf> {
    if uri.scheme() == "file" {
        SystemPathBuf::from_path_buf(uri.to_file_path().ok()?).ok()
    } else {
        None
    }
}
