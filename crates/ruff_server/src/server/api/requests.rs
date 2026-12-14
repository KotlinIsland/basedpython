mod code_action;
mod code_action_resolve;
mod completion;
mod config_options;
mod diagnostic;
mod execute_command;
mod explain_rule;
mod format;
mod format_range;
mod format_sample;
mod format_settings;
mod hover;
mod linters;
mod rules;
mod shutdown;

use super::{
    define_document_uri,
    traits::{
        BackgroundDocumentRequestHandler, BackgroundRequestHandler, RequestHandler,
        SyncRequestHandler,
    },
};
pub(super) use code_action::CodeActions;
pub(super) use code_action_resolve::CodeActionResolve;
pub(super) use completion::Completion;
pub(super) use config_options::ConfigOptionsHandler;
pub(super) use diagnostic::DocumentDiagnostic;
pub(super) use execute_command::ExecuteCommand;
pub(super) use explain_rule::ExplainRule;
pub(super) use format::Format;
pub(super) use format_range::FormatRange;
pub(super) use format_sample::FormatSampleHandler;
pub(super) use format_settings::FormatSettingsHandler;
pub(super) use hover::Hover;
pub(super) use linters::LintersHandler;
pub(super) use rules::RulesHandler;
pub(super) use shutdown::ShutdownHandler;

type FormatResponse = Option<Vec<lsp_types::TextEdit>>;
