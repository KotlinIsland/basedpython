mod code_action;
mod code_action_resolve;
mod completion;
mod diagnostic;
mod execute_command;
mod format;
mod format_range;
mod hover;
mod shutdown;

use super::{
    define_document_uri,
    traits::{
        BackgroundDocumentRequestHandler, BackgroundRequestHandler, RequestHandler,
        SyncRequestHandler,
    },
};
pub(super) use code_action::CodeActions;
pub(crate) use code_action::code_actions;
pub(super) use code_action_resolve::CodeActionResolve;
pub(crate) use code_action_resolve::{fix_all_edit_from, resolve_code_action};
pub(super) use completion::Completion;
pub(crate) use completion::completions;
pub(super) use diagnostic::DocumentDiagnostic;
pub(super) use execute_command::ExecuteCommand;
pub(super) use format::Format;
pub(crate) use format::{format_document, keep_cell_trailing_newline};
pub(super) use format_range::FormatRange;
pub(crate) use format_range::format_document_range;
pub(super) use hover::Hover;
pub(crate) use hover::hover;
pub(super) use shutdown::ShutdownHandler;

type FormatResponse = Option<Vec<lsp_types::TextEdit>>;
