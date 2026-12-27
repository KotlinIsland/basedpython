use std::collections::HashMap;

use anyhow::Context;
use lsp_types::Uri;
use ruff_db::system::{System, SystemPath, SystemPathBuf};
use ruff_macros::Combine;
use ruff_python_ast::PythonVersion;
use ruff_ranged_value::{RangedValue, ValueSource};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use strum::IntoEnumIterator;
use ty_combine::Combine;
use ty_ide::{AutoImportStyle, CompletionSettings, InlayHintSettings};
use ty_project::metadata::Options as TyOptions;
use ty_project::metadata::options::EnvironmentOptions;
use ty_project::metadata::python_version::SupportedPythonVersion;
use ty_project::metadata::value::RelativePathBuf;
use ty_project::{CheckMode, UseUv};

use super::settings::{ExperimentalSettings, GlobalSettings, WorkspaceSettings};
use crate::logging::LogLevel;
use crate::session::client::Client;
use crate::system::WorkspaceTrust;

/// Initialization options that are set once at server startup that never change.
///
/// There are two sets of options that are defined here:
/// 1. Options that are static, set once and are required at server startup. Any changes to these
///    options require a server restart to take effect.
/// 2. Options that are dynamic and can change during the runtime of the server, such as the
///    diagnostic mode.
///
/// The dynamic options are also accepted during the initialization phase, so that we can support
/// clients that do not support the `workspace/didChangeConfiguration` notification.
///
/// Note that this structure has a limitation in that there's no way to specify different options
/// for different workspaces in the initialization options which means that the server will not
/// support multiple workspaces for clients that do not implement the `workspace/configuration`
/// endpoint. Most editors support this endpoint, so this is not a significant limitation.
#[derive(Clone, Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InitializationOptions {
    /// The log level for the language server.
    pub(crate) log_level: Option<LogLevel>,

    /// Path to the log file, defaults to stderr if not set.
    ///
    /// Tildes (`~`) and environment variables (e.g., `$HOME`) are expanded.
    pub(crate) log_file: Option<SystemPathBuf>,

    /// Whether the client trusts the files in this workspace.
    ///
    /// This corresponds to VS Code's [Workspace Trust]. `untrustedWorkspace: true`
    /// means Restricted Mode. The default is `false` (trusted).
    /// Restart the server to change this setting.
    ///
    /// [Workspace Trust]: https://code.visualstudio.com/docs/editing/workspaces/workspace-trust
    #[serde(default, rename = "untrustedWorkspace")]
    pub(crate) workspace_trust: WorkspaceTrust,

    /// The remaining client options.
    ///
    /// Most of these options are dynamic and can change while the server is running. Static
    /// experimental options are resolved during initialization.
    #[serde(flatten)]
    pub(crate) options: ClientOptions,
}

impl InitializationOptions {
    /// Create the initialization options from the given JSON value that corresponds to the
    /// initialization options sent by the client.
    ///
    /// Invalid settings fall back to defaults, except that the workspace trust setting is
    /// preserved. An invalid trust setting fails initialization instead of granting trust.
    pub(crate) fn from_value(
        options: Option<Value>,
    ) -> anyhow::Result<(Self, Option<serde_json::Error>)> {
        let Some(options) = options else {
            return Ok((Self::default(), None));
        };

        // Parse trust separately so an unrelated deserialization error cannot turn an
        // untrusted workspace into a trusted one.
        let workspace_trust = match options.get("untrustedWorkspace") {
            Some(value) => WorkspaceTrust::deserialize(value)
                .context("Invalid `untrustedWorkspace` setting")?,
            None => WorkspaceTrust::default(),
        };

        match serde_json::from_value(options) {
            Ok(options) => Ok((options, None)),
            Err(error) => Ok((
                Self {
                    workspace_trust,
                    ..Self::default()
                },
                Some(error),
            )),
        }
    }

    /// Returns the uv mode that overrides editor, project, and script settings.
    /// Untrusted workspaces always force [`UseUv::Off`]. In a trusted workspace,
    /// this returns the mode from `TY_UV`, or `None` if the variable is unset.
    pub(super) fn uv_override(&self, system: &dyn System) -> Option<RangedValue<UseUv>> {
        if self.workspace_trust == WorkspaceTrust::Untrusted {
            Some(RangedValue::new(UseUv::Off, ValueSource::Editor))
        } else {
            UseUv::from_system(system).map(RangedValue::cli)
        }
    }

    pub(super) fn experimental_use_uv(&self) -> Option<RangedValue<UseUv>> {
        self.options
            .global
            .experimental
            .as_ref()
            .and_then(|experimental| experimental.use_uv)
            .map(|mode| RangedValue::new(mode, ValueSource::Editor))
    }
}

/// Options that configure the behavior of the language server.
///
/// This is the direct representation of the options that the client sends to the server when
/// asking for workspace configuration. These options are dynamic and can change during the runtime
/// of the server via the `workspace/didChangeConfiguration` notification.
///
/// The representation of the options is split into two parts:
/// 1. Global options contains options that are global to the language server. They are applied to
///    all workspaces managed by the language server.
/// 2. Workspace options contains options that are specific to a workspace. They are applied to the
///    workspace these options are associated with.
#[derive(Clone, Combine, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ClientOptions {
    #[serde(flatten)]
    pub global: GlobalOptions,

    #[serde(flatten)]
    pub workspace: WorkspaceOptions,

    /// Additional options that aren't valid as per the schema but we accept it to provide better
    /// error message to the user.
    #[serde(flatten)]
    pub unknown: HashMap<String, Value>,
}

impl ClientOptions {
    #[must_use]
    pub fn with_diagnostic_mode(mut self, diagnostic_mode: DiagnosticMode) -> Self {
        self.global.diagnostic_mode = Some(diagnostic_mode);
        self
    }

    #[must_use]
    pub fn with_disable_language_services(mut self, disable_language_services: bool) -> Self {
        self.workspace.disable_language_services = Some(disable_language_services);
        self
    }

    #[must_use]
    pub fn with_variable_types_inlay_hints(mut self, variable_types: bool) -> Self {
        self.workspace
            .inlay_hints
            .get_or_insert_default()
            .variable_types = Some(variable_types);
        self
    }

    #[must_use]
    pub fn with_auto_import(mut self, enabled: bool) -> Self {
        self.workspace
            .completions
            .get_or_insert_default()
            .auto_import = Some(enabled);
        self
    }

    #[must_use]
    pub fn with_postfix_templates(mut self, enabled: bool) -> Self {
        self.workspace
            .completions
            .get_or_insert_default()
            .postfix_templates = Some(enabled);
        self
    }

    #[must_use]
    pub fn with_import_style(mut self, style: ImportStyleOption) -> Self {
        self.workspace
            .completions
            .get_or_insert_default()
            .import_style = Some(style);
        self
    }

    #[must_use]
    pub fn with_complete_function_parentheses(mut self, enabled: bool) -> Self {
        self.workspace
            .completions
            .get_or_insert_default()
            .complete_function_parentheses = Some(enabled);
        self
    }

    #[must_use]
    pub fn with_show_syntax_errors(mut self, show_syntax_errors: bool) -> Self {
        self.global.show_syntax_errors = Some(show_syntax_errors);
        self
    }

    #[must_use]
    pub fn with_unknown(mut self, unknown: HashMap<String, Value>) -> Self {
        self.unknown = unknown;
        self
    }
}

/// Options that are global to the language server.
///
/// These are the dynamic options that are applied to all workspaces managed by the language
/// server.
#[derive(Clone, Combine, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GlobalOptions {
    /// Diagnostic mode for the language server.
    pub diagnostic_mode: Option<DiagnosticMode>,

    /// Experimental features that the server provides on an opt-in basis.
    pub experimental: Option<Experimental>,

    /// If `true` or [`None`], show syntax errors as diagnostics.
    ///
    /// This is useful when using ty with other language servers, allowing the user to refer
    /// to syntax errors from only one source.
    pub show_syntax_errors: Option<bool>,

    /// where `by/testItems` takes the tests from: pytest's own collection, or the server's
    /// reading of the text
    pub test_collection: Option<TestCollection>,
}

impl GlobalOptions {
    pub(crate) fn into_settings(self) -> GlobalSettings {
        let experimental = self
            .experimental
            .map_or_default(Experimental::into_settings);

        GlobalSettings {
            diagnostic_mode: self.diagnostic_mode.unwrap_or_default(),
            experimental,
            show_syntax_errors: self.show_syntax_errors.unwrap_or(true),
            test_collection: self.test_collection.unwrap_or_default(),
        }
    }
}

/// `testCollection`: where `by/testItems` takes the tests from
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TestCollection {
    /// pytest's own collection, run in the background, which reads the project's configuration and
    /// plugins as a run does
    #[default]
    Pytest,
    /// the server's reading of the text, which runs nothing
    Static,
}

impl Combine for TestCollection {
    fn combine_with(&mut self, _other: Self) {}
}

/// Options that are specific to a workspace.
///
/// These are the dynamic options that are applied to a specific workspace.
#[derive(Clone, Combine, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceOptions {
    /// Inline configuration, overrides settings from the configuration file.
    pub configuration: Option<ConfigurationMap>,

    /// Path to a `basedpython.toml` or `ty.toml` file, similar to `--config-file` on the CLI
    pub configuration_file: Option<String>,

    /// Whether to disable language services like code completions, hover, etc.
    pub disable_language_services: Option<bool>,

    /// Options to configure inlay hints.
    pub inlay_hints: Option<InlayHintOptions>,

    /// Options to configure completions.
    pub completions: Option<CompletionOptions>,

    /// how the server lints, as `by lint` does
    pub lint: Option<ToolOptions>,

    /// how the server formats, as `by format` does
    pub format: Option<ToolOptions>,

    /// Information about the currently active Python environment in the VS Code Python extension.
    ///
    /// This is relevant only for VS Code and is populated by the ty VS Code extension.
    pub python_extension: Option<PythonExtension>,

    /// the directories an editor's project model names as source roots, which resolve imports as
    /// first-party module roots after the project's own, see
    /// [`ty_project::ProjectMetadata::set_source_roots`]. a relative path is relative to the
    /// workspace folder
    pub source_roots: Option<Vec<SystemPathBuf>>,
}

/// the options of the linter or of the formatter
#[derive(Clone, Combine, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ToolOptions {
    /// whether the server does it at all. it does where this is not set
    pub enable: Option<bool>,
}

impl ToolOptions {
    fn is_enabled(options: Option<&Self>) -> bool {
        options.and_then(|options| options.enable).unwrap_or(true)
    }
}

impl WorkspaceOptions {
    pub(crate) fn into_settings(
        self,
        root: &SystemPath,
        client: &Client,
        system: &dyn System,
    ) -> WorkspaceSettings {
        let configuration_file = self.configuration_file.and_then(|config_file| {
            match shellexpand::full_with_context(
                &config_file,
                || system.env_var("HOME").ok(),
                |var| match system.env_var(var) {
                    Ok(val) => Ok(Some(val)),
                    Err(std::env::VarError::NotPresent) => Ok(None),
                    Err(e) => Err(e),
                },
            ) {
                Ok(path) => Some(SystemPath::absolute(&*path, root)),
                Err(error) => {
                    client.show_error_message(format_args!(
                        "Failed to expand the environment variables \
                                for the `ty.configuration_file` setting: {error}"
                    ));
                    None
                }
            }
        });

        let options_overrides =
            self.configuration.and_then(|map| {
                match TyOptions::deserialize_with(
                    ValueSource::Editor,
                    serde::de::value::MapDeserializer::new(map.0.into_iter()),
                    ty_python_semantic::default_lint_registry(),
                ) {
                    Ok(options) => Some(options),
                    Err(error) => {
                        client.show_error_message(format_args!(
                            "Invalid `ty.configuration` options: {error}"
                        ));
                        None
                    }
                }
            });

        let override_options = options_overrides
            .filter(|options| options != &TyOptions::default())
            .map(Box::new);
        let mut fallback_environment = EnvironmentOptions::default();

        if let Some(extension) = self.python_extension
            && let Some(active_environment) = extension.active_environment
        {
            fallback_environment.python = Some(RelativePathBuf::python_extension(
                active_environment.executable.sys_prefix,
            ));

            fallback_environment.python_version = active_environment
                .version
                .as_ref()
                .and_then(resolve_editor_python_version)
                .map(RangedValue::python_extension);

            if let Some(python) = &fallback_environment.python {
                tracing::debug!(
                    "Using the Python environment selected in your editor \
                    in case the configuration doesn't specify a Python environment: {python}",
                    python = python.path()
                );
            }

            if let Some(version) = &fallback_environment.python_version {
                tracing::debug!(
                    "Using the Python version selected in your editor: {version} \
                    in case the configuration doesn't specify a Python version",
                );
            }
        }

        let fallback_options = if fallback_environment == EnvironmentOptions::default() {
            None
        } else {
            Some(Box::new(TyOptions {
                environment: Some(fallback_environment),
                ..TyOptions::default()
            }))
        };

        let source_roots = self.source_roots.unwrap_or_default();

        WorkspaceSettings {
            disable_language_services: self.disable_language_services.unwrap_or_default(),
            lint: ToolOptions::is_enabled(self.lint.as_ref()),
            format: ToolOptions::is_enabled(self.format.as_ref()),
            inlay_hints: self
                .inlay_hints
                .map_or_default(InlayHintOptions::into_settings),
            completions: self
                .completions
                .map_or_default(CompletionOptions::into_settings),
            configuration_file,
            override_options,
            fallback_options,
            source_roots,
        }
    }
}

/// Resolve the selected editor Python version, if ty supports it.
fn resolve_editor_python_version(version: &EnvironmentVersion) -> Option<SupportedPythonVersion> {
    let warn_unsupported_editor_python_version = || {
        tracing::warn!(
            "Unsupported Python version `{}.{}` selected in your editor; ty won't set \
            the Python version to the selected interpreter's version. Expected one of {}.",
            version.major,
            version.minor,
            SupportedPythonVersion::iter()
                .map(|version| format!("`{version}`"))
                .collect::<Vec<_>>()
                .join(", ")
        );
    };

    let python_version = u8::try_from(version.major)
        .and_then(|major| {
            u8::try_from(version.minor).map(|minor| PythonVersion::from((major, minor)))
        })
        .inspect_err(|_| warn_unsupported_editor_python_version())
        .ok()?;

    SupportedPythonVersion::try_from(python_version)
        .inspect_err(|_| warn_unsupported_editor_python_version())
        .ok()
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(transparent)]
pub struct ConfigurationMap(Map<String, Value>);

impl From<Map<String, Value>> for ConfigurationMap {
    fn from(map: Map<String, Value>) -> Self {
        Self(map)
    }
}

impl Combine for ConfigurationMap {
    fn combine_with(&mut self, _other: Self) {}
}

#[derive(Clone, Combine, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InlayHintOptions {
    variable_types: Option<bool>,
    call_argument_names: Option<bool>,
    parametrize_argument_names: Option<bool>,
    inferred_raises: Option<bool>,
    inferred_variance: Option<bool>,
    inferred_reification: Option<bool>,
    call_type_arguments: Option<bool>,
    type_argument_names: Option<bool>,
    inferred_override: Option<bool>,
    inferred_reads: Option<bool>,
    parameter_stability: Option<bool>,
    derived_dependencies: Option<bool>,
    inferred_invalidations: Option<bool>,
    numeric_promotions: Option<bool>,
    revealed_types: Option<bool>,
    implicit_parameters: Option<bool>,
    implicit_self: Option<bool>,
    lambda_parameter_types: Option<bool>,
    inherited_parameter_types: Option<bool>,
    inherited_parameter_defaults: Option<bool>,
    return_types: Option<bool>,
    inferred_parameter_types: Option<bool>,
    fixture_parameter_types: Option<bool>,
    inferred_base_type_arguments: Option<bool>,
    property_types: Option<bool>,
    implicit_arguments: Option<bool>,
    enum_values: Option<bool>,
    stub_types: Option<bool>,
    stub_only_members: Option<bool>,
    template_binding_types: Option<bool>,
    resolved_templates: Option<bool>,
}

impl InlayHintOptions {
    fn into_settings(self) -> InlayHintSettings {
        InlayHintSettings {
            variable_types: self.variable_types.unwrap_or(true),
            call_argument_names: self.call_argument_names.unwrap_or(true),
            parametrize_argument_names: self.parametrize_argument_names.unwrap_or(true),
            inferred_raises: self.inferred_raises.unwrap_or(true),
            inferred_variance: self.inferred_variance.unwrap_or(true),
            inferred_reification: self.inferred_reification.unwrap_or(true),
            call_type_arguments: self.call_type_arguments.unwrap_or(true),
            type_argument_names: self.type_argument_names.unwrap_or(true),
            inferred_override: self.inferred_override.unwrap_or(true),
            inferred_reads: self.inferred_reads.unwrap_or(true),
            parameter_stability: self.parameter_stability.unwrap_or(true),
            derived_dependencies: self.derived_dependencies.unwrap_or(true),
            inferred_invalidations: self.inferred_invalidations.unwrap_or(true),
            numeric_promotions: self.numeric_promotions.unwrap_or(true),
            revealed_types: self.revealed_types.unwrap_or(true),
            implicit_parameters: self.implicit_parameters.unwrap_or(true),
            implicit_self: self.implicit_self.unwrap_or(true),
            lambda_parameter_types: self.lambda_parameter_types.unwrap_or(true),
            inherited_parameter_types: self.inherited_parameter_types.unwrap_or(true),
            inherited_parameter_defaults: self.inherited_parameter_defaults.unwrap_or(true),
            inferred_return_types: self.return_types.unwrap_or(true),
            inferred_parameter_types: self.inferred_parameter_types.unwrap_or(true),
            fixture_parameter_types: self.fixture_parameter_types.unwrap_or(true),
            inferred_base_type_arguments: self.inferred_base_type_arguments.unwrap_or(true),
            property_types: self.property_types.unwrap_or(true),
            implicit_arguments: self.implicit_arguments.unwrap_or(true),
            enum_values: self.enum_values.unwrap_or(true),
            stub_types: self.stub_types.unwrap_or(true),
            stub_only_members: self.stub_only_members.unwrap_or(true),
            template_binding_types: self.template_binding_types.unwrap_or(true),
            resolved_templates: self.resolved_templates.unwrap_or(true),
        }
    }
}

#[derive(Clone, Combine, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CompletionOptions {
    auto_import: Option<bool>,
    /// whether `.` after an expression offers the postfix templates that rewrite it
    postfix_templates: Option<bool>,
    /// Whether callable completions should insert parentheses.
    complete_function_parentheses: Option<bool>,
    /// how an auto-import brings in a member of a module the file imports nothing from yet
    import_style: Option<ImportStyleOption>,
}

/// `completions.importStyle`: `"from"` writes `from pathlib import Path`, `"module"` writes
/// `import pathlib` and reads `pathlib.Path`
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ImportStyleOption {
    From,
    Module,
}

impl Combine for ImportStyleOption {
    fn combine_with(&mut self, _other: Self) {}
}

impl CompletionOptions {
    // N.B. It's important for the defaults here to
    // match the defaults for `CompletionSettings`.
    // This is because `WorkspaceSettings::default()`
    // uses `CompletionSettings::default()`. But
    // `WorkspaceOptions::default().into_settings()` will use this
    // definition.
    fn into_settings(self) -> CompletionSettings {
        CompletionSettings {
            auto_import: self.auto_import.unwrap_or(true),
            postfix_templates: self.postfix_templates.unwrap_or(true),
            // basedpython defaults this on — see `CompletionSettings::default`
            complete_function_parentheses: self.complete_function_parentheses.unwrap_or(true),
            import_style: match self.import_style {
                Some(ImportStyleOption::Module) => AutoImportStyle::ModuleImport,
                Some(ImportStyleOption::From) | None => AutoImportStyle::FromImport,
            },
        }
    }
}

/// Diagnostic mode for the language server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagnosticMode {
    /// Disable all diagnostics so that ty can be used as an LSP only
    Off,

    /// Check only currently open files.
    #[default]
    OpenFilesOnly,

    /// Check all files in the workspace.
    Workspace,
}

impl DiagnosticMode {
    /// Returns `true` if the diagnostic mode is set to check all files in the workspace.
    pub(crate) const fn is_workspace(self) -> bool {
        matches!(self, DiagnosticMode::Workspace)
    }

    /// Returns `true` if the diagnostic mode is set to check only currently open files.
    pub(crate) const fn is_open_files_only(self) -> bool {
        matches!(self, DiagnosticMode::OpenFilesOnly)
    }

    /// Returns this diagnostic mode as a check mode.
    ///
    /// This returns `None` when diagnostics are disabled.
    pub(crate) const fn to_check_mode(self) -> Option<CheckMode> {
        match self {
            DiagnosticMode::Off => None,
            DiagnosticMode::OpenFilesOnly => Some(CheckMode::OpenFiles),
            DiagnosticMode::Workspace => Some(CheckMode::AllFiles),
        }
    }

    pub(crate) const fn is_off(self) -> bool {
        matches!(self, DiagnosticMode::Off)
    }
}

impl Combine for DiagnosticMode {
    fn combine_with(&mut self, other: Self) {
        // Diagnostic mode is a global option but as it can be updated without a server restart,
        // it is part of the dynamic option set. But, there's no easy way to enforce the fact that
        // this option should not be set for individual workspaces. The ty VS Code extension
        // enforces this but we're not in control of other clients.
        //
        // So, this is a workaround to ensure that if the diagnostic mode is set to `workspace` in
        // either an initialization options or one of the workspace options, it is always set to
        // `workspace` in the global options.
        if other != DiagnosticMode::default() {
            *self = other;
        }
    }
}

#[derive(Clone, Combine, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Experimental {
    /// Controls which uv integrations ty uses.
    ///
    /// Deprecated for script environments. Set `project-manager.script` in the ty configuration instead.
    /// This setting is resolved during initialization. Changing it requires restarting the server.
    /// All uv integrations are disabled in untrusted workspaces.
    pub use_uv: Option<UseUv>,
}

impl Experimental {
    fn into_settings(self) -> ExperimentalSettings {
        // `use_uv` is resolved separately before project discovery because changing it requires
        // rebuilding every project database.
        let Self { use_uv: _ } = self;
        ExperimentalSettings {}
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PythonExtension {
    active_environment: Option<ActiveEnvironment>,
}

impl Combine for PythonExtension {
    fn combine_with(&mut self, _other: Self) {
        panic!(
            "`python_extension` is not expected to be combined with the initialization options as \
            it's only set by the ty VS Code extension in the `workspace/configuration` request."
        );
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ActiveEnvironment {
    executable: PythonExecutable,
    #[deprecated]
    environment: Option<PythonEnvironment>,
    version: Option<EnvironmentVersion>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EnvironmentVersion {
    major: i64,
    minor: i64,
    #[deprecated(
        note = "Not provided by all clients (Zed, VS Code when using the Python Environment extension). Use `major` and `minor` instead."
    )]
    patch: Option<i64>,
    #[deprecated(
        note = "Not provided by all clients (Zed, VS Code when using the Python Environment extension)."
    )]
    sys_version: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PythonEnvironment {
    #[deprecated]
    folder_uri: Option<Uri>,
    #[deprecated]
    #[serde(rename = "type")]
    kind: Option<String>,
    #[deprecated]
    name: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PythonExecutable {
    #[deprecated]
    uri: Option<Uri>,
    sys_prefix: SystemPathBuf,
}

#[cfg(test)]
mod tests {
    use strum::IntoEnumIterator;
    use ty_ide::{InlayHintKind, InlayHintSettings, TemplateInlayHintKind};

    use super::InlayHintOptions;

    fn settings_with_off(setting: &str) -> InlayHintSettings {
        serde_json::from_value::<InlayHintOptions>(serde_json::json!({ setting: false }))
            .unwrap_or_else(|error| panic!("`{setting}` is not an `inlayHints` option: {error}"))
            .into_settings()
    }

    /// the name a hint is tagged with is the option a client turns it off by, and
    /// turning it off hides that kind of hint and no other
    #[test]
    fn each_hint_kind_is_turned_off_by_the_option_it_names() {
        for kind in InlayHintKind::iter() {
            let settings = settings_with_off(kind.setting());
            for other in InlayHintKind::iter() {
                assert_eq!(
                    settings.enabled(other),
                    other != kind,
                    "`{}: false` switched {other:?}",
                    kind.setting(),
                );
            }
            assert!(TemplateInlayHintKind::iter().all(|other| settings.template_enabled(other)));
        }

        for kind in TemplateInlayHintKind::iter() {
            let settings = settings_with_off(kind.setting());
            for other in TemplateInlayHintKind::iter() {
                assert_eq!(
                    settings.template_enabled(other),
                    other != kind,
                    "`{}: false` switched {other:?}",
                    kind.setting(),
                );
            }
            assert!(InlayHintKind::iter().all(|other| settings.enabled(other)));
        }
    }
}
