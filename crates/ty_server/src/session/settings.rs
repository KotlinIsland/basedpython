use ruff_db::diagnostic::Diagnostic;
use ruff_db::system::SystemPathBuf;
use ty_ide::{CompletionSettings, InlayHintSettings};
use ty_project::metadata::Options;

use super::options::{DiagnosticMode, TestCollection};

/// Resolved client settings that are shared across all workspaces.
#[derive(Clone, Default, Debug, PartialEq)]
pub(crate) struct GlobalSettings {
    pub(super) diagnostic_mode: DiagnosticMode,
    pub(super) experimental: ExperimentalSettings,
    pub(super) show_syntax_errors: bool,
    pub(super) test_collection: TestCollection,
}

impl GlobalSettings {
    pub(crate) fn diagnostic_mode(&self) -> DiagnosticMode {
        self.diagnostic_mode
    }

    /// where `by/testItems` takes the tests from, when a request does not say
    pub(crate) fn test_collection(&self) -> TestCollection {
        self.test_collection
    }

    /// Whether a diagnostic should be included in result IDs and LSP output.
    pub(crate) fn should_show_diagnostic(&self, diagnostic: &Diagnostic) -> bool {
        let Self {
            diagnostic_mode: _,
            experimental: ExperimentalSettings {},
            show_syntax_errors,
            test_collection: _,
        } = self;

        *show_syntax_errors || !diagnostic.is_invalid_syntax()
    }
}

#[derive(Clone, Default, Debug, PartialEq)]
pub(crate) struct ExperimentalSettings;

/// Resolved client settings for a specific workspace.
///
/// These settings are meant to be used directly by the server, and are *not* a 1:1 representation
/// with how the client sends them.
#[derive(Default, Debug)]
pub(crate) struct WorkspaceSettings {
    pub(super) disable_language_services: bool,
    pub(super) lint: bool,
    pub(super) format: bool,
    pub(super) inlay_hints: InlayHintSettings,
    pub(super) completions: CompletionSettings,
    pub(super) configuration_file: Option<SystemPathBuf>,
    pub(super) override_options: Option<Box<Options>>,
    pub(super) fallback_options: Option<Box<Options>>,
    pub(super) source_roots: Vec<SystemPathBuf>,
}

impl WorkspaceSettings {
    pub(crate) fn is_language_services_disabled(&self) -> bool {
        self.disable_language_services
    }

    /// whether the server lints the workspace
    pub(crate) fn lints(&self) -> bool {
        self.lint
    }

    /// whether the server formats the workspace
    pub(crate) fn formats(&self) -> bool {
        self.format
    }

    pub(crate) fn configuration_file(&self) -> Option<&SystemPathBuf> {
        self.configuration_file.as_ref()
    }

    pub(crate) fn override_options(&self) -> Option<&Options> {
        self.override_options.as_deref()
    }

    pub(crate) fn fallback_options(&self) -> Option<&Options> {
        self.fallback_options.as_deref()
    }

    /// the source roots the editor names, as it names them: a relative one is relative to the
    /// workspace folder, see [`ty_project::ProjectMetadata::set_source_roots`]
    pub(crate) fn source_roots(&self) -> &[SystemPathBuf] {
        &self.source_roots
    }

    pub(crate) fn inlay_hints(&self) -> &InlayHintSettings {
        &self.inlay_hints
    }

    pub(crate) fn completions(&self) -> &CompletionSettings {
        &self.completions
    }
}
