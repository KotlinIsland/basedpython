use lsp_types::{
    self as types, ClientCapabilities, CodeActionKind, CodeActionOptions, CompletionOptions,
    DiagnosticOptions, DiagnosticProvider, DocumentOnTypeFormattingOptions, InlayHintOptions,
    MarkupKind, NotebookCellLanguage, NotebookDocumentFilterWithCells, NotebookSelector,
    RenameOptions, ResourceOperationKind, Save, SaveOptions, SemanticTokensLegend,
    SemanticTokensOptions, ServerCapabilities, SignatureHelpOptions, TextDocumentSyncKind,
    TextDocumentSyncOptions, WorkDoneProgressOptions,
};
use ruff_server::OpenDocument;
use std::str::FromStr;

use crate::PositionEncoding;
use crate::server::OPTIMIZE_IMPORTS;

bitflags::bitflags! {
    /// Represents the resolved client capabilities for the language server.
    ///
    /// This tracks various capabilities that the client supports.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub(crate) struct ResolvedClientCapabilities: u64 {
        const WORKSPACE_DIAGNOSTIC_REFRESH = 1 << 0;
        const INLAY_HINT_REFRESH = 1 << 1;
        const PULL_DIAGNOSTICS = 1 << 2;
        const TYPE_DEFINITION_LINK_SUPPORT = 1 << 3;
        const DEFINITION_LINK_SUPPORT = 1 << 4;
        const DECLARATION_LINK_SUPPORT = 1 << 5;
        const PREFER_MARKDOWN_IN_HOVER = 1 << 6;
        const MULTILINE_SEMANTIC_TOKENS = 1 << 7;
        const SIGNATURE_LABEL_OFFSET_SUPPORT = 1 << 8;
        const SIGNATURE_ACTIVE_PARAMETER_SUPPORT = 1 << 9;
        const HIERARCHICAL_DOCUMENT_SYMBOL_SUPPORT = 1 << 10;
        const WORK_DONE_PROGRESS = 1 << 11;
        const FILE_WATCHER_SUPPORT = 1 << 12;
        const RELATIVE_FILE_WATCHER_SUPPORT = 1 << 13;
        const DIAGNOSTIC_DYNAMIC_REGISTRATION = 1 << 14;
        const WORKSPACE_CONFIGURATION = 1 << 15;
        const COMPLETION_ITEM_LABEL_DETAILS_SUPPORT = 1 << 16;
        const DIAGNOSTIC_RELATED_INFORMATION = 1 << 17;
        const PREFER_MARKDOWN_IN_COMPLETION = 1 << 18;
        const COMPLETION_ITEM_SNIPPET_SUPPORT = 1 << 19;
        const FULL_DIAGNOSTIC_OUTPUT = 1 << 20;
        const IMPLEMENTATION_LINK_SUPPORT = 1 << 21;
        const TRIGGER_SIGNATURE_HELP_COMMAND = 1 << 22;
        const LANGUAGE_INJECTION = 1 << 23;
        const SEMANTIC_TOKENS_REFRESH = 1 << 24;
        const CODE_ACTION_EDIT_RESOLVE = 1 << 25;
        const FOLDING_RANGE_LINE_FOLDING_ONLY = 1 << 26;
        const FOLDING_RANGE_COLLAPSED_TEXT = 1 << 27;
        const FOLDING_RANGE_KIND_DOCSTRING = 1 << 28;
        const FOLDING_RANGE_KIND_FUNCTION = 1 << 29;
        const FOLDING_RANGE_KIND_CLASS = 1 << 30;
        const FOLDING_RANGE_KIND_STRING = 1 << 31;
        const FOLDING_RANGE_KIND_COLLECTION = 1 << 32;
        const FOLDING_RANGE_KIND_ANNOTATION = 1 << 33;
        const COMPLETION_ITEM_ADJUST_INDENTATION = 1 << 34;
        const COMPLETION_INSERTS_AS_IS = 1 << 35;
        const UNREACHABLE_WITHOUT_SEMANTIC_TOKENS = 1 << 36;
        const UNREACHABLE_SEMANTIC_TOKEN_MODIFIER = 1 << 37;
        const WORKSPACE_EDIT_CHANGE_ANNOTATIONS = 1 << 38;
        const WORKSPACE_EDIT_RENAME_FILE = 1 << 39;
        const CODE_LENS_REFRESH = 1 << 40;
        const DIAGNOSTIC_MARKDOWN = 1 << 41;
    }
}

impl std::fmt::Display for ResolvedClientCapabilities {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut f = f.debug_list();
        for (name, _) in self.iter_names() {
            f.entry(&name);
        }
        f.finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SupportedCommand {
    Debug,
    /// Run the project's `manage.py` with the given arguments.
    RunManage,
    /// Declare and install a dependency by running `uv add`.
    AddDependency,
}

impl SupportedCommand {
    /// Returns the identifier of the command.
    pub(crate) const fn identifier(self) -> &'static str {
        match self {
            SupportedCommand::Debug => "ty.printDebugInformation",
            SupportedCommand::RunManage => "ty.runManageCommand",
            SupportedCommand::AddDependency => "ty.addDependency",
        }
    }

    /// Returns all the commands that the server currently supports.
    const fn all() -> [SupportedCommand; 3] {
        [
            SupportedCommand::Debug,
            SupportedCommand::RunManage,
            SupportedCommand::AddDependency,
        ]
    }
}

impl FromStr for SupportedCommand {
    type Err = anyhow::Error;

    fn from_str(name: &str) -> anyhow::Result<Self, Self::Err> {
        Ok(match name {
            "ty.printDebugInformation" => Self::Debug,
            "ty.runManageCommand" => Self::RunManage,
            "ty.addDependency" => Self::AddDependency,
            _ => return Err(anyhow::anyhow!("Invalid command `{name}`")),
        })
    }
}

/// Returns the preferred markup kind, derived from preference list.
fn preferred_markup_kind(formats: &[MarkupKind]) -> Option<&MarkupKind> {
    formats
        .iter()
        .find(|markup_kind| matches!(markup_kind, MarkupKind::Markdown | MarkupKind::PlainText))
}

impl ResolvedClientCapabilities {
    /// Returns `true` if the client supports workspace diagnostic refresh.
    pub(crate) const fn supports_workspace_diagnostic_refresh(self) -> bool {
        self.contains(Self::WORKSPACE_DIAGNOSTIC_REFRESH)
    }

    /// Returns `true` if the client supports workspace configuration.
    pub(crate) const fn supports_workspace_configuration(self) -> bool {
        self.contains(Self::WORKSPACE_CONFIGURATION)
    }

    /// Returns `true` if the client supports inlay hint refresh.
    pub(crate) const fn supports_inlay_hint_refresh(self) -> bool {
        self.contains(Self::INLAY_HINT_REFRESH)
    }

    /// Returns `true` if the client supports code lens refresh.
    pub(crate) const fn supports_code_lens_refresh(self) -> bool {
        self.contains(Self::CODE_LENS_REFRESH)
    }

    /// Returns `true` if the client supports refreshing semantic tokens.
    pub(crate) const fn supports_semantic_tokens_refresh(self) -> bool {
        self.contains(Self::SEMANTIC_TOKENS_REFRESH)
    }

    /// Returns `true` if the client supports pull diagnostics.
    pub(crate) const fn supports_pull_diagnostics(self) -> bool {
        self.contains(Self::PULL_DIAGNOSTICS)
    }

    /// Returns `true` if the client supports definition links in goto type definition.
    pub(crate) const fn supports_type_definition_link(self) -> bool {
        self.contains(Self::TYPE_DEFINITION_LINK_SUPPORT)
    }

    /// Returns `true` if the client supports definition links in goto definition.
    pub(crate) const fn supports_definition_link(self) -> bool {
        self.contains(Self::DEFINITION_LINK_SUPPORT)
    }

    /// Returns `true` if the client supports definition links in goto declaration.
    pub(crate) const fn supports_declaration_link(self) -> bool {
        self.contains(Self::DECLARATION_LINK_SUPPORT)
    }

    /// Returns `true` if the client supports location links in goto implementation.
    pub(crate) const fn supports_implementation_link(self) -> bool {
        self.contains(Self::IMPLEMENTATION_LINK_SUPPORT)
    }

    /// Returns `true` if the client prefers markdown in hover responses.
    pub(crate) const fn prefers_markdown_in_hover(self) -> bool {
        self.contains(Self::PREFER_MARKDOWN_IN_HOVER)
    }

    /// Returns `true` if the client supports multiline semantic tokens.
    pub(crate) const fn supports_multiline_semantic_tokens(self) -> bool {
        self.contains(Self::MULTILINE_SEMANTIC_TOKENS)
    }

    /// Returns `true` if the client supports signature label offsets in signature help.
    pub(crate) const fn supports_signature_label_offset(self) -> bool {
        self.contains(Self::SIGNATURE_LABEL_OFFSET_SUPPORT)
    }

    /// Returns `true` if the client supports per-signature active parameter in signature help.
    pub(crate) const fn supports_signature_active_parameter(self) -> bool {
        self.contains(Self::SIGNATURE_ACTIVE_PARAMETER_SUPPORT)
    }

    /// Returns `true` if the client supports hierarchical document symbols.
    pub(crate) const fn supports_hierarchical_document_symbols(self) -> bool {
        self.contains(Self::HIERARCHICAL_DOCUMENT_SYMBOL_SUPPORT)
    }

    /// Returns `true` if the client supports work done progress.
    pub(crate) const fn supports_work_done_progress(self) -> bool {
        self.contains(Self::WORK_DONE_PROGRESS)
    }

    /// Returns `true` if the client supports file watcher capabilities.
    pub(crate) const fn supports_file_watcher(self) -> bool {
        self.contains(Self::FILE_WATCHER_SUPPORT)
    }

    /// Returns `true` if the client supports relative file watcher capabilities.
    ///
    /// This permits specifying a "base uri" that a glob is interpreted
    /// relative to.
    pub(crate) const fn supports_relative_file_watcher(self) -> bool {
        self.contains(Self::RELATIVE_FILE_WATCHER_SUPPORT)
    }

    /// Returns `true` if the client supports dynamic registration for diagnostic capabilities.
    pub(crate) const fn supports_diagnostic_dynamic_registration(self) -> bool {
        self.contains(Self::DIAGNOSTIC_DYNAMIC_REGISTRATION)
    }

    /// Returns `true` if the client has related information support for diagnostics.
    pub(crate) const fn supports_diagnostic_related_information(self) -> bool {
        self.contains(Self::DIAGNOSTIC_RELATED_INFORMATION)
    }

    /// Returns `true` if the client supports opening fully rendered diagnostics.
    pub(crate) const fn supports_full_diagnostic_output(self) -> bool {
        self.contains(Self::FULL_DIAGNOSTIC_OUTPUT)
    }

    /// returns `true` if the client asks, with `experimental.diagnosticMarkdown`, for the message
    /// of a diagnostic that quotes a piece of code to come as markdown too, in its `data`
    pub(crate) const fn supports_diagnostic_markdown(self) -> bool {
        self.contains(Self::DIAGNOSTIC_MARKDOWN)
    }

    /// Returns `true` if the client supports "label details" in completion items.
    pub(crate) const fn supports_completion_item_label_details(self) -> bool {
        self.contains(Self::COMPLETION_ITEM_LABEL_DETAILS_SUPPORT)
    }

    /// basedpython: whether the client takes a workspace edit as ordered `documentChanges` whose
    /// text edits may carry change annotations, so that some of an edit can be left for the
    /// user to confirm
    pub(crate) const fn supports_workspace_edit_change_annotations(self) -> bool {
        self.contains(Self::WORKSPACE_EDIT_CHANGE_ANNOTATIONS)
    }

    /// basedpython: whether the client renames a file a workspace edit's `documentChanges` asks it to
    pub(crate) const fn supports_workspace_edit_rename_file(self) -> bool {
        self.contains(Self::WORKSPACE_EDIT_RENAME_FILE)
    }

    /// Returns `true` if the client can ask for a code action's edit later, with
    /// `codeAction/resolve`, rather than needing it in the `textDocument/codeAction` reply.
    pub(crate) const fn supports_code_action_edit_resolve(self) -> bool {
        self.contains(Self::CODE_ACTION_EDIT_RESOLVE)
    }

    /// Returns `true` if the client supports snippets in completion items.
    pub(crate) const fn supports_completion_item_snippets(self) -> bool {
        self.contains(Self::COMPLETION_ITEM_SNIPPET_SUPPORT)
    }

    /// returns `true` if a completion item can ask the client to indent each new line of its
    /// text as the line the item is accepted on (`insertTextMode: adjustIndentation`)
    pub(crate) const fn supports_completion_item_adjust_indentation(self) -> bool {
        self.contains(Self::COMPLETION_ITEM_ADJUST_INDENTATION)
    }

    /// returns `true` if the client indents each new line of a completion's text as the line the
    /// completion is accepted on: a completion that asks it to, where it can be asked, and
    /// otherwise every one, unless the client says it inserts the text as it is
    ///
    /// a client that says neither is taken to adjust: VS Code says it does, and the client of
    /// the `JetBrains` IDEs says nothing about it and adjusts
    pub(crate) const fn completion_adjusts_indentation(self) -> bool {
        self.supports_completion_item_adjust_indentation()
            || !self.contains(Self::COMPLETION_INSERTS_AS_IS)
    }

    /// Returns `true` if the client prefers Markdown over plain text in completion items.
    pub(crate) const fn prefers_markdown_in_completion(self) -> bool {
        self.contains(Self::PREFER_MARKDOWN_IN_COMPLETION)
    }

    /// Returns `true` if the client supports the `ty.triggerParameterHints` completion command.
    pub(crate) const fn supports_trigger_parameter_hints_command(self) -> bool {
        self.contains(Self::TRIGGER_SIGNATURE_HELP_COMMAND)
    }

    /// Returns `true` if the client asks for `by/injections` and paints the
    /// fragments itself.
    ///
    /// It has to say so, because the answer changes what the semantic tokens
    /// mean: a client that paints a fragment in the language it was told does
    /// not want a `string` token drawn over the result, and a client that does
    /// not inject would be left with the fragment unhighlighted if the token
    /// were dropped.
    pub(crate) const fn supports_language_injection(self) -> bool {
        self.contains(Self::LANGUAGE_INJECTION)
    }

    /// returns `true` if the client asks, with `experimental.unreachableWithoutSemanticTokens`,
    /// for no semantic token inside code reported as unreachable
    ///
    /// it has to ask, because what a token does to unreachable code depends on how the client
    /// draws the `Unnecessary` tag. a client that greys the code with a colour of the same weight
    /// as a token's, as `IntelliJ` does, has the token's colour win, so of `print(1)` only the
    /// parentheses would be grey; without the tokens its own highlighting lies under the grey. a
    /// client that fades the code instead, as VS Code does, wants the tokens under the fade
    pub(crate) const fn leaves_unreachable_code_without_semantic_tokens(self) -> bool {
        self.contains(Self::UNREACHABLE_WITHOUT_SEMANTIC_TOKENS)
            && !self.marks_unreachable_semantic_tokens()
    }

    /// returns `true` if the client asks, with `experimental.unreachableSemanticTokenModifier`,
    /// for every token inside code reported as unreachable to carry the `unreachable` modifier,
    /// and for a token on every part of that code that has none — `return`, `(`, `,` — so that
    /// it can fade all of it in its own colours. a client that asks for both this and
    /// `unreachableWithoutSemanticTokens` gets this
    pub(crate) const fn marks_unreachable_semantic_tokens(self) -> bool {
        self.contains(Self::UNREACHABLE_SEMANTIC_TOKEN_MODIFIER)
    }

    /// returns `true` if the client folds whole lines only, as
    /// `textDocument.foldingRange.lineFoldingOnly` says
    pub(crate) const fn folds_whole_lines_only(self) -> bool {
        self.contains(Self::FOLDING_RANGE_LINE_FOLDING_ONLY)
    }

    /// returns `true` if the client shows a folding range's `collapsedText`
    pub(crate) const fn supports_folding_range_collapsed_text(self) -> bool {
        self.contains(Self::FOLDING_RANGE_COLLAPSED_TEXT)
    }

    /// returns `true` if the client listed `kind` among the folding range kinds it supports
    ///
    /// only basedpython's own kinds are asked about: the kinds LSP defines are sent to every
    /// client, which the specification requires to handle a kind it does not know
    pub(crate) const fn supports_folding_range_kind(self, kind: ty_ide::FoldingRangeKind) -> bool {
        match Self::folding_range_kind_flag(kind) {
            Some(flag) => self.contains(flag),
            None => true,
        }
    }

    /// the flag a client that lists basedpython's own folding range `kind` is given. `None` for
    /// a kind LSP defines, which no client lists
    const fn folding_range_kind_flag(kind: ty_ide::FoldingRangeKind) -> Option<Self> {
        match kind {
            ty_ide::FoldingRangeKind::Comment
            | ty_ide::FoldingRangeKind::Imports
            | ty_ide::FoldingRangeKind::Region => None,
            ty_ide::FoldingRangeKind::Docstring => Some(Self::FOLDING_RANGE_KIND_DOCSTRING),
            ty_ide::FoldingRangeKind::Function => Some(Self::FOLDING_RANGE_KIND_FUNCTION),
            ty_ide::FoldingRangeKind::Class => Some(Self::FOLDING_RANGE_KIND_CLASS),
            ty_ide::FoldingRangeKind::String => Some(Self::FOLDING_RANGE_KIND_STRING),
            ty_ide::FoldingRangeKind::Collection => Some(Self::FOLDING_RANGE_KIND_COLLECTION),
            ty_ide::FoldingRangeKind::Annotation => Some(Self::FOLDING_RANGE_KIND_ANNOTATION),
        }
    }

    pub(super) fn new(client_capabilities: &ClientCapabilities) -> Self {
        let mut flags = Self::empty();

        let workspace = client_capabilities.workspace.as_ref();
        let text_document = client_capabilities.text_document.as_ref();

        if workspace
            .and_then(|workspace| workspace.diagnostics.as_ref()?.refresh_support)
            .unwrap_or_default()
        {
            flags |= Self::WORKSPACE_DIAGNOSTIC_REFRESH;
        }

        if workspace
            .and_then(|workspace| workspace.configuration)
            .unwrap_or_default()
        {
            flags |= Self::WORKSPACE_CONFIGURATION;
        }

        if workspace
            .and_then(|workspace| workspace.inlay_hint.as_ref()?.refresh_support)
            .unwrap_or_default()
        {
            flags |= Self::INLAY_HINT_REFRESH;
        }

        if workspace
            .and_then(|workspace| workspace.code_lens.as_ref()?.refresh_support)
            .unwrap_or_default()
        {
            flags |= Self::CODE_LENS_REFRESH;
        }

        if workspace
            .and_then(|workspace| workspace.semantic_tokens.as_ref()?.refresh_support)
            .unwrap_or_default()
        {
            flags |= Self::SEMANTIC_TOKENS_REFRESH;
        }

        if let Some(workspace_edit) =
            workspace.and_then(|workspace| workspace.workspace_edit.as_ref())
            && workspace_edit.document_changes == Some(true)
        {
            if workspace_edit.change_annotation_support.is_some() {
                flags |= Self::WORKSPACE_EDIT_CHANGE_ANNOTATIONS;
            }
            if workspace_edit
                .resource_operations
                .as_ref()
                .is_some_and(|operations| operations.contains(&ResourceOperationKind::Rename))
            {
                flags |= Self::WORKSPACE_EDIT_RENAME_FILE;
            }
        }

        if let Some(capabilities) =
            workspace.and_then(|workspace| workspace.did_change_watched_files.as_ref())
        {
            if capabilities.dynamic_registration == Some(true) {
                flags |= Self::FILE_WATCHER_SUPPORT;
            }
            if capabilities.relative_pattern_support == Some(true) {
                flags |= Self::RELATIVE_FILE_WATCHER_SUPPORT;
            }
        }

        if let Some(diagnostic) =
            text_document.and_then(|text_document| text_document.diagnostic.as_ref())
        {
            flags |= Self::PULL_DIAGNOSTICS;

            if diagnostic.dynamic_registration == Some(true) {
                flags |= Self::DIAGNOSTIC_DYNAMIC_REGISTRATION;
            }
        }

        if let Some(publish_diagnostics) =
            text_document.and_then(|text_document| text_document.publish_diagnostics.as_ref())
        {
            if publish_diagnostics
                .diagnostics_capabilities
                .related_information
                == Some(true)
            {
                flags |= Self::DIAGNOSTIC_RELATED_INFORMATION;
            }
        }

        if client_capabilities
            .experimental
            .as_ref()
            // Protocol: https://docs.astral.sh/ty/features/language-server/#full-diagnostic-output
            .and_then(|experimental| experimental.get("fullDiagnosticOutput"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or_default()
        {
            flags |= Self::FULL_DIAGNOSTIC_OUTPUT;
        }

        if client_capabilities
            .experimental
            .as_ref()
            .and_then(|experimental| experimental.get("commands")?.get("commands")?.as_array())
            .is_some_and(|commands| {
                commands
                    .iter()
                    .any(|command| command.as_str() == Some("ty.triggerParameterHints"))
            })
        {
            flags |= Self::TRIGGER_SIGNATURE_HELP_COMMAND;
        }

        if client_capabilities
            .experimental
            .as_ref()
            .and_then(|experimental| experimental.get("languageInjection"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or_default()
        {
            flags |= Self::LANGUAGE_INJECTION;
        }

        if client_capabilities
            .experimental
            .as_ref()
            .and_then(|experimental| experimental.get("unreachableWithoutSemanticTokens"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or_default()
        {
            flags |= Self::UNREACHABLE_WITHOUT_SEMANTIC_TOKENS;
        }

        if client_capabilities
            .experimental
            .as_ref()
            .and_then(|experimental| experimental.get("unreachableSemanticTokenModifier"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or_default()
        {
            flags |= Self::UNREACHABLE_SEMANTIC_TOKEN_MODIFIER;
        }

        if client_capabilities
            .experimental
            .as_ref()
            .and_then(|experimental| experimental.get("diagnosticMarkdown"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or_default()
        {
            flags |= Self::DIAGNOSTIC_MARKDOWN;
        }

        if text_document
            .and_then(|text_document| text_document.type_definition?.link_support)
            .unwrap_or_default()
        {
            flags |= Self::TYPE_DEFINITION_LINK_SUPPORT;
        }

        if text_document
            .and_then(|text_document| text_document.definition?.link_support)
            .unwrap_or_default()
        {
            flags |= Self::DEFINITION_LINK_SUPPORT;
        }

        if text_document
            .and_then(|text_document| text_document.declaration?.link_support)
            .unwrap_or_default()
        {
            flags |= Self::DECLARATION_LINK_SUPPORT;
        }

        if text_document
            .and_then(|text_document| text_document.implementation?.link_support)
            .unwrap_or_default()
        {
            flags |= Self::IMPLEMENTATION_LINK_SUPPORT;
        }

        if text_document
            .and_then(|document| document.hover.as_ref())
            .and_then(|hover| preferred_markup_kind(hover.content_format.as_deref()?))
            == Some(&MarkupKind::Markdown)
        {
            flags |= Self::PREFER_MARKDOWN_IN_HOVER;
        }

        if text_document
            .and_then(|document| document.completion.as_ref())
            .and_then(|completion| completion.completion_item.as_ref())
            .and_then(|completion_item| {
                preferred_markup_kind(completion_item.documentation_format.as_deref()?)
            })
            == Some(&MarkupKind::Markdown)
        {
            flags |= Self::PREFER_MARKDOWN_IN_COMPLETION;
        }

        if text_document
            .and_then(|text_document| {
                text_document
                    .semantic_tokens
                    .as_ref()?
                    .multiline_token_support
            })
            .unwrap_or_default()
        {
            flags |= Self::MULTILINE_SEMANTIC_TOKENS;
        }

        if text_document
            .and_then(|text_document| {
                text_document
                    .signature_help
                    .as_ref()?
                    .signature_information
                    .as_ref()?
                    .parameter_information
                    .as_ref()?
                    .label_offset_support
            })
            .unwrap_or_default()
        {
            flags |= Self::SIGNATURE_LABEL_OFFSET_SUPPORT;
        }

        if text_document
            .and_then(|text_document| {
                text_document
                    .signature_help
                    .as_ref()?
                    .signature_information
                    .as_ref()?
                    .active_parameter_support
            })
            .unwrap_or_default()
        {
            flags |= Self::SIGNATURE_ACTIVE_PARAMETER_SUPPORT;
        }

        if text_document
            .and_then(|text_document| {
                text_document
                    .document_symbol
                    .as_ref()?
                    .hierarchical_document_symbol_support
            })
            .unwrap_or_default()
        {
            flags |= Self::HIERARCHICAL_DOCUMENT_SYMBOL_SUPPORT;
        }

        if client_capabilities
            .window
            .as_ref()
            .and_then(|window| window.work_done_progress)
            .unwrap_or_default()
        {
            flags |= Self::WORK_DONE_PROGRESS;
        }

        if text_document
            .and_then(|text_document| text_document.completion.as_ref())
            .and_then(|completion| completion.completion_item.as_ref())
            .and_then(|completion_item| completion_item.label_details_support)
            .unwrap_or_default()
        {
            flags |= Self::COMPLETION_ITEM_LABEL_DETAILS_SUPPORT;
        }

        if text_document
            .and_then(|text_document| text_document.code_action.as_ref())
            .and_then(|code_action| code_action.resolve_support.as_ref())
            .is_some_and(|resolve| resolve.properties.iter().any(|property| property == "edit"))
        {
            flags |= Self::CODE_ACTION_EDIT_RESOLVE;
        }

        if text_document
            .and_then(|text_document| text_document.completion.as_ref())
            .and_then(|completion| completion.completion_item.as_ref())
            .and_then(|completion_item| completion_item.snippet_support)
            .unwrap_or_default()
        {
            flags |= Self::COMPLETION_ITEM_SNIPPET_SUPPORT;
        }

        let completion = text_document.and_then(|text_document| text_document.completion.as_ref());
        if completion
            .and_then(|completion| completion.completion_item.as_ref())
            .and_then(|completion_item| completion_item.insert_text_mode_support.as_ref())
            .is_some_and(|support| {
                support
                    .value_set
                    .contains(&lsp_types::InsertTextMode::AdjustIndentation)
            })
        {
            flags |= Self::COMPLETION_ITEM_ADJUST_INDENTATION;
        }
        if completion.and_then(|completion| completion.insert_text_mode)
            == Some(lsp_types::InsertTextMode::AsIs)
        {
            flags |= Self::COMPLETION_INSERTS_AS_IS;
        }

        let folding_range =
            text_document.and_then(|text_document| text_document.folding_range.as_ref());
        if folding_range
            .and_then(|folding_range| folding_range.line_folding_only)
            .unwrap_or_default()
        {
            flags |= Self::FOLDING_RANGE_LINE_FOLDING_ONLY;
        }
        if folding_range
            .and_then(|folding_range| folding_range.folding_range.as_ref()?.collapsed_text)
            .unwrap_or_default()
        {
            flags |= Self::FOLDING_RANGE_COLLAPSED_TEXT;
        }
        let folding_range_kinds = folding_range
            .and_then(|folding_range| {
                folding_range
                    .folding_range_kind
                    .as_ref()?
                    .value_set
                    .as_ref()
            })
            .map(Vec::as_slice)
            .unwrap_or_default();
        for kind in ty_ide::FoldingRangeKind::CUSTOM {
            if let Some(name) = kind.as_lsp_custom()
                && let Some(flag) = Self::folding_range_kind_flag(kind)
                && folding_range_kinds.iter().any(
                    |listed| matches!(listed, types::FoldingRangeKind::Custom(listed) if listed == name),
                )
            {
                flags |= flag;
            }
        }

        flags
    }
}

/// the flags of `by`'s commands that an editor starts `by` with, for the `by` this server is
/// part of: each command by name, and each flag by its long name in camelCase —
/// `sessionFile` is `--session-file`
///
/// `initialize` answers with them under `experimental`, each command an object of its flags
/// set to `true`, so that an editor knows what the `by` it already talks to takes without
/// running it to read its `--help`:
///
/// ```json
/// { "repl": { "events": true, "inPlace": true, "module": true, "sessionFile": true }, "run": { ... } }
/// ```
///
/// `inPlace` is how both commands always run a program, and stays named for the editors that
/// pass `--in-place` to a `by` that names it, and fall back to an older way of running otherwise
///
/// `sourceRoot` is `--source-root`, which each command that checks, runs or builds the project's
/// modules takes, for an editor to give it the source roots it gives the server as `sourceRoots`.
/// `generate-api-file` and `merge-driver` take none: the project's api is what its own module
/// roots hold
///
/// `by command-line-flags` prints the same table, for an editor that starts a `by` other than the
/// one whose server it talks to, such as one on a remote machine or in a container
pub const COMMAND_LINE_FLAGS: [(&str, &[&str]); 9] = [
    ("build", &["sourceRoot"]),
    ("check", &["sourceRoot"]),
    ("collect-tests", &["sourceRoot"]),
    ("compile", &["sourceRoot"]),
    (
        "export-environment",
        &["installedAt", "map", "python", "sourceRoot", "unless"],
    ),
    (
        "repl",
        &["events", "inPlace", "module", "sessionFile", "sourceRoot"],
    ),
    ("restage", &["sourceRoot"]),
    (
        "run",
        &[
            "coverage",
            "inPlace",
            "launcher",
            "notes",
            "profile",
            "sourceRoot",
        ],
    ),
    ("transpile", &["sourceRoot"]),
];

/// what a flag of [`COMMAND_LINE_FLAGS`] has come to do since a `by` first took it, which its name
/// alone does not say: the command, the flag, and each thing it does, answered with after the
/// flag's name, so `host` of `events` is `eventsHost`
///
/// `by repl --events` takes a host before its port, sends the session's source, and is asked to
/// interrupt the session, which on windows it cannot be: a console's ctrl-c goes to every process
/// of the console, an editor's own among them, and to no one of them alone
pub const FLAG_FEATURES: &[(&str, &str, &[&str])] = &[(
    "repl",
    "events",
    if cfg!(windows) {
        &["host", "session"]
    } else {
        &["host", "interrupt", "session"]
    },
)];

/// [`COMMAND_LINE_FLAGS`] and [`FLAG_FEATURES`], as `initialize` answers with them under
/// `experimental` and `by command-line-flags` prints them
pub fn command_line_capabilities() -> serde_json::Value {
    COMMAND_LINE_FLAGS
        .iter()
        .map(|(command, flags)| {
            let features = FLAG_FEATURES
                .iter()
                .filter(|(of, _, _)| of == command)
                .flat_map(|(_, flag, features)| {
                    features.iter().map(move |feature| {
                        let (first, rest) = feature.split_at(1);
                        format!("{flag}{}{rest}", first.to_ascii_uppercase())
                    })
                });
            let flags = flags
                .iter()
                .map(|flag| (*flag).to_owned())
                .chain(features)
                .map(|name| (name, serde_json::Value::Bool(true)))
                .collect();
            ((*command).to_owned(), serde_json::Value::Object(flags))
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// Creates the server capabilities based on the resolved client capabilities and resolved global
/// settings from the initialization options.
///
/// `lints` is whether the server lints and formats too.
pub(crate) fn server_capabilities(
    position_encoding: PositionEncoding,
    resolved_client_capabilities: ResolvedClientCapabilities,
    lints: bool,
) -> ServerCapabilities {
    let diagnostic_provider =
        if resolved_client_capabilities.supports_diagnostic_dynamic_registration() {
            // If the client supports dynamic registration, we will register the diagnostic
            // capabilities dynamically based on the `ty.diagnosticMode` setting.
            None
        } else {
            // Otherwise, we always advertise support for workspace and pull diagnostics.
            Some(DiagnosticProvider::DiagnosticOptions(
                server_diagnostic_options(true),
            ))
        };

    let mut code_action_kinds: Vec<_> = std::iter::once(CodeActionKind::QuickFix)
        .chain(
            ty_ide::RefactorKind::ALL
                .iter()
                .map(|kind| CodeActionKind::new(kind.code_action_kind())),
        )
        .chain(std::iter::once(OPTIMIZE_IMPORTS))
        .collect();
    if lints {
        for kind in OpenDocument::code_action_kinds() {
            if !code_action_kinds.contains(&kind) {
                code_action_kinds.push(kind);
            }
        }
    }

    // each workspace can turn linting and formatting on or off, and has yet to say. where one is off
    // its requests are answered with nothing
    ServerCapabilities {
        document_formatting_provider: lints.then(|| true.into()),
        document_range_formatting_provider: lints.then(|| true.into()),
        position_encoding: Some(position_encoding.into()),
        code_action_provider: Some(
            CodeActionOptions {
                code_action_kinds: Some(code_action_kinds),
                resolve_provider: Some(true),
                ..CodeActionOptions::default()
            }
            .into(),
        ),

        execute_command_provider: Some(types::ExecuteCommandOptions {
            commands: SupportedCommand::all()
                .map(|command| command.identifier().to_string())
                .to_vec(),
            work_done_progress_options: WorkDoneProgressOptions {
                work_done_progress: Some(false),
            },
        }),

        diagnostic_provider,
        text_document_sync: Some(
            TextDocumentSyncOptions {
                open_close: Some(true),
                change: Some(TextDocumentSyncKind::Incremental),
                save: Some(Save::SaveOptions(SaveOptions {
                    include_text: Some(false),
                })),
                ..Default::default()
            }
            .into(),
        ),
        type_definition_provider: Some(true.into()),
        definition_provider: Some(true.into()),
        declaration_provider: Some(true.into()),
        implementation_provider: Some(true.into()),
        references_provider: Some(true.into()),
        rename_provider: Some(server_rename_options().into()),
        document_highlight_provider: Some(true.into()),
        hover_provider: Some(true.into()),
        signature_help_provider: Some(SignatureHelpOptions {
            // `:` is here for django templates, where a filter's argument is
            // written after one and nothing else opens an argument. LSP has no
            // way to vary these per language, so python documents see the
            // requests too — and turn them away, see
            // `triggered_by_a_template_character`.
            trigger_characters: Some(vec!["(".to_string(), ",".to_string(), ":".to_string()]),
            retrigger_characters: Some(vec![")".to_string()]),
            work_done_progress_options: WorkDoneProgressOptions::default(),
        }),
        inlay_hint_provider: Some(InlayHintOptions::default().into()),
        semantic_tokens_provider: Some(
            SemanticTokensOptions {
                work_done_progress_options: WorkDoneProgressOptions::default(),
                legend: SemanticTokensLegend {
                    token_types: ty_ide::SemanticTokenType::all()
                        .iter()
                        .map(|token_type| token_type.as_lsp_concept().into())
                        .collect(),
                    token_modifiers: ty_ide::SemanticTokenModifier::all_names()
                        .iter()
                        .map(|&s| s.into())
                        .collect(),
                },
                range: Some(true.into()),
                full: Some(true.into()),
            }
            .into(),
        ),
        completion_provider: Some(CompletionOptions {
            // `%`, `|` and `{` are here for django templates: the interesting
            // positions in a template are right after `{%`, `{{` and `|`, and
            // none of them is a word character the client would trigger on by
            // itself. LSP has no way to vary these per language, so python
            // documents see the requests too — and turn them away, see
            // `triggered_by_a_template_character`.
            trigger_characters: Some(vec![
                '.'.to_string(),
                '"'.to_string(),
                '\''.to_string(),
                '{'.to_string(),
                '%'.to_string(),
                '|'.to_string(),
            ]),
            ..Default::default()
        }),
        // every lens the server produces already carries its command: deciding
        // that a lens exists at all is the same walk that works out what it would
        // run, so there is nothing left for a `codeLens/resolve` to fill in and it
        // is deliberately not offered
        code_lens_provider: Some(types::CodeLensOptions {
            resolve_provider: Some(false),
            work_done_progress_options: WorkDoneProgressOptions::default(),
        }),
        // `:` ends a clause header, which is when a clause that continues a compound statement —
        // `else`, `except`, a further `case` — is moved out to that statement. No other character
        // finishes something whose layout the parser decides.
        document_on_type_formatting_provider: Some(DocumentOnTypeFormattingOptions {
            first_trigger_character: ":".to_string(),
            more_trigger_character: None,
        }),
        selection_range_provider: Some(true.into()),
        folding_range_provider: Some(true.into()),
        document_symbol_provider: Some(true.into()),
        workspace_symbol_provider: Some(true.into()),
        notebook_document_sync: Some(
            lsp_types::NotebookDocumentSyncOptions {
                save: Some(false),
                notebook_selector: [NotebookSelector::NotebookDocumentFilterWithCells(
                    NotebookDocumentFilterWithCells {
                        notebook: None,
                        cells: vec![NotebookCellLanguage {
                            language: "python".to_string(),
                        }],
                    },
                )]
                .to_vec(),
            }
            .into(),
        ),
        workspace: Some(lsp_types::WorkspaceOptions {
            workspace_folders: Some(lsp_types::WorkspaceFoldersServerCapabilities {
                // N.B. It seems this is purely informational:
                // https://github.com/microsoft/language-server-protocol/issues/1720#issuecomment-1514732305
                supported: Some(true),
                change_notifications: Some(true.into()),
            }),
            file_operations: Some(lsp_types::FileOperationOptions {
                will_rename: Some(will_rename_registration()),
                did_create: Some(did_create_registration()),
                ..Default::default()
            }),
            ..Default::default()
        }),
        type_hierarchy_provider: Some(true.into()),
        call_hierarchy_provider: Some(true.into()),
        experimental: Some(experimental_capabilities()),
        ..Default::default()
    }
}

/// what `initialize` answers with under `experimental`: the flags of `by`'s commands, see
/// [`command_line_capabilities`], `testItemsChanged`, that the server sends `by/testItemsChanged`
/// when the answer to `by/testItems` changes, and takes `testCollection` in its params,
/// `collectTests`, that it answers `by/collectTests`, `sourceRoots`, that it takes the
/// `sourceRoots` option, and `playwrightEndpoint`, that `by run pytest` reads
/// `BY_PLAYWRIGHT_ENDPOINT`
fn experimental_capabilities() -> serde_json::Value {
    let mut capabilities = command_line_capabilities();
    if let Some(capabilities) = capabilities.as_object_mut() {
        for capability in [
            TEST_ITEMS_CHANGED_CAPABILITY,
            COLLECT_TESTS_CAPABILITY,
            SOURCE_ROOTS_CAPABILITY,
            PLAYWRIGHT_ENDPOINT_CAPABILITY,
        ] {
            capabilities.insert(capability.to_owned(), serde_json::Value::Bool(true));
        }
    }
    capabilities
}

/// the name of the capability `by/testItemsChanged` is advertised by
const TEST_ITEMS_CHANGED_CAPABILITY: &str = "testItemsChanged";

/// the name of the capability `by/collectTests` is advertised by
const COLLECT_TESTS_CAPABILITY: &str = "collectTests";

/// the name of the capability the `sourceRoots` option is advertised by, which an editor checks
/// for before sending it, as a server that does not take it warns of an unknown option
const SOURCE_ROOTS_CAPABILITY: &str = "sourceRoots";

/// the name of the capability `BY_PLAYWRIGHT_ENDPOINT` is advertised by, which an editor checks
/// for before setting it, as a `by` that does not read it launches a browser of its own
const PLAYWRIGHT_ENDPOINT_CAPABILITY: &str = "playwrightEndpoint";

/// Which renames the client should ask about before it carries them out.
///
/// Two filters, and both are needed for the same feature. A **file** rename is a module renamed —
/// every module lives in one file, and the extensions listed are the ones the module resolver
/// accepts. A **folder** rename is a *package* renamed, which renames every module inside it, and
/// the client sends only the folder (never its contents), so a server that asked for files alone
/// would be told nothing at all about the rename that changes the most names.
///
/// The folder pattern cannot be narrowed the way the file one is: a directory has no extension to
/// match on, and whether it is a package is a question about the search paths rather than about its
/// name. So every folder rename is asked about, and the ones that turn out not to be packages cost
/// one request that answers with no edits.
fn will_rename_registration() -> lsp_types::FileOperationRegistrationOptions {
    module_and_package_filters()
}

/// which creations the client should report once they are on disk: the same modules and packages
/// a rename is asked about, since what a request may name next is a module the client just made —
/// the module a definition is moved into. the server's own watcher reports a creation too, but
/// only some time after it, and a request the client sends in between is answered from a file
/// system on which the module is not there yet
fn did_create_registration() -> lsp_types::FileOperationRegistrationOptions {
    module_and_package_filters()
}

fn module_and_package_filters() -> lsp_types::FileOperationRegistrationOptions {
    fn filter(
        glob: &str,
        kind: lsp_types::FileOperationPatternKind,
    ) -> lsp_types::FileOperationFilter {
        lsp_types::FileOperationFilter {
            scheme: Some("file".to_string()),
            pattern: lsp_types::FileOperationPattern {
                glob: glob.to_string(),
                matches: Some(kind),
                options: None,
            },
        }
    }

    lsp_types::FileOperationRegistrationOptions {
        filters: vec![
            filter(
                "**/*.{py,pyi,by,byi}",
                lsp_types::FileOperationPatternKind::File,
            ),
            filter("**", lsp_types::FileOperationPatternKind::Folder),
        ],
    }
}

/// Creates the default [`DiagnosticOptions`] for the server.
pub(crate) fn server_diagnostic_options(workspace_diagnostics: bool) -> DiagnosticOptions {
    DiagnosticOptions {
        identifier: Some(crate::DIAGNOSTIC_NAME.to_string()),
        inter_file_dependencies: true,
        workspace_diagnostics,
        work_done_progress_options: WorkDoneProgressOptions {
            // Currently, the server only supports reporting work done progress for "workspace"
            // diagnostic mode.
            work_done_progress: Some(workspace_diagnostics),
        },
    }
}

fn server_rename_options() -> RenameOptions {
    RenameOptions {
        prepare_provider: Some(true),
        work_done_progress_options: WorkDoneProgressOptions::default(),
    }
}
