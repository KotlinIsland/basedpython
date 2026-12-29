use crate::GlobFilterCheckMode;
use crate::glob::{
    AbsolutePortableGlobPattern, ExcludeFilter, ExcludeFilterBuilder, IncludeExcludeFilter,
    IncludeFilter, IncludeFilterBuilder, PortableGlobKind, PortableGlobPattern,
};
use crate::linter::LinterOption;
use crate::metadata::pyproject::{ResolveRequiresPythonError, resolve_requires_python_lower_bound};
use crate::metadata::python_version::SupportedPythonVersion;
use crate::metadata::settings::{BuildSettings, OverrideSettings, SrcSettings};
use crate::{Db, UseUv};

use super::PackagingEnvironment;
use super::settings::{EditorSettings, Override, Settings, TerminalSettings};
use crate::metadata::value::{RelativeGlobPattern, RelativePathBuf};
use crate::uv::WorkspaceMember;
use anyhow::Context;
use ordermap::OrderMap;
use pep440_rs::VersionSpecifiers;
use ruff_db::RustDoc;
#[cfg(feature = "junit")]
use ruff_db::diagnostic::render::JunitRenderer;
use ruff_db::diagnostic::render::{
    ConciseRenderer, FullRenderer, GithubRenderer, GitlabRenderer, Renderer, SarifRenderer,
};
use ruff_db::diagnostic::{
    Annotation, Diagnostic, DiagnosticId, DisplayDiagnosticConfig, FileResolver, ISSUE_TRACKER_URL,
    ProgramIdentity, Severity, Span, SubDiagnostic, SubDiagnosticSeverity,
};
use ruff_db::system::{System, SystemPath, SystemPathBuf};
use ruff_db::vendored::VendoredFileSystem;
use ruff_linter::line_width::{IndentWidth, LineLength};
use ruff_macros::{Combine, OptionsMetadata, RustDoc};
use ruff_options_metadata::{OptionSet, OptionSetKind, OptionsMetadata, Visit};
use ruff_python_ast::PythonVersion;
use ruff_python_stdlib::identifiers::is_identifier;
use ruff_ranged_value::{RangedValue, ValueSource, ValueSourceGuard};
use ruff_text_size::TextRange;
use ruff_workspace::options::{FormatOptions, LintOptions};
use rustc_hash::FxHasher;
use serde::de::value::SeqAccessDeserializer;
use serde::de::{IntoDeserializer, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::{self, Debug, Display};
use std::hash::BuildHasherDefault;
use std::ops::Deref;
use std::sync::Arc;
use strum::IntoEnumIterator;
use thiserror::Error;
use ty_combine::Combine;
use ty_module_resolver::{
    ModuleGlobError, ModuleGlobSet, ModuleGlobSetBuilder, PACKAGE_INITIALIZERS, SearchPathSettings,
    SearchPathSettingsError, SearchPaths,
};
use ty_python_core::platform::PythonPlatform;
use ty_python_core::program::{MisconfigurationStrategy, ProgramSettings, PythonEnvironmentError};
use ty_python_semantic::lint::{Level, LintRegistry, LintSource, RuleSelection};
use ty_python_semantic::types::ProgramEnvironment;
use ty_python_semantic::types::return_value_markers::names_a_marked_declaration;
use ty_python_semantic::{
    AnalysisSettings, ExperimentalSettings, NarrowUnstable, PythonEnvironment,
    PythonVersionFileSource, PythonVersionSource, PythonVersionWithSource, ReturnTypeInference,
    SitePackagesDiscoveryError, SitePackagesPaths, SoundTypesImplications, SysPrefixPathOrigin,
    TypeCheckingPreset, UserPackages, inferred_python_version_source_annotation,
};
use ty_static::EnvVars;

#[derive(
    Debug,
    Default,
    Clone,
    PartialEq,
    Eq,
    Combine,
    Serialize,
    Deserialize,
    OptionsMetadata,
    get_size2::GetSize,
)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct Options {
    /// The defaults that `rules` and `analysis` start from.
    ///
    /// A preset decides which diagnostics exist and which of them are enabled, and it supplies
    /// the default for every `analysis` option. Both tables are still read, and both still win
    /// over the preset, so a preset is a starting point rather than a straitjacket.
    ///
    /// * `strict`: every diagnostic is enabled, and every analysis option that buys soundness
    ///   is on. This is the default.
    /// * `ty-compatible`: the defaults of [ty](https://github.com/astral-sh/ty), which
    ///   basedpython is built on. basedpython's own diagnostics and analysis options are off,
    ///   so that a project reports what ty itself would report. A diagnostic that doesn't exist
    ///   in ty can't be enabled under this preset, not even with `rules = { all = "error" }`.
    ///
    /// Defaults to `strict`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"strict"#,
        value_type = r#""strict" | "ty-compatible""#,
        example = r#"
            type-checking-preset = "ty-compatible"
        "#
    )]
    pub type_checking_preset: Option<RangedValue<TypeCheckingPreset>>,

    /// Path to the JSON file that records existing lint diagnostics for this project.
    /// Relative paths are resolved against the project root. Use `ty check --update-baseline`
    /// to create or update the file.
    ///
    /// Diagnostic baselines are in preview. The file format may change between ty releases.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"null"#,
        value_type = "str",
        example = r#"baseline = "ty-baseline.json""#
    )]
    pub baseline: Option<RelativePathBuf>,

    /// Configures the project manager ty uses.
    #[option_group]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_manager: Option<ProjectManagerOptions>,

    /// Configures the type checking environment.
    #[option_group]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<EnvironmentOptions>,

    #[serde(skip_serializing_if = "Option::is_none")]
    #[option_group]
    pub src: Option<SrcOptions>,

    /// Configures the enabled rules and their severity.
    ///
    /// The keys are either rule names or `all` to set a default severity for all rules.
    /// See [the rules documentation](https://ty.dev/rules) for a list of all available rules.
    ///
    /// Valid severities are:
    ///
    /// * `ignore`: Disable the rule.
    /// * `warn`: Enable the rule and create a warning diagnostic.
    /// * `error`: Enable the rule and create an error diagnostic.
    ///
    /// By default, ty exits with code 1 if it emits any warning or error diagnostics.
    /// Set `terminal.error-on-warning` to `false` to exit with code 0 if all diagnostics have `warning` severity.
    ///
    /// If the same table specifies both a rule's current name and an alias, the current name takes precedence.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"{...}"#,
        value_type = r#"dict[RuleName | "all", "ignore" | "warn" | "error"]"#,
        example = r#"
            [tool.ty.rules]
            possibly-unresolved-reference = "warn"
            division-by-zero = "ignore"
        "#
    )]
    pub rules: Option<Rules>,

    #[serde(skip_serializing_if = "Option::is_none")]
    #[option_group]
    pub terminal: Option<TerminalOptions>,

    #[serde(skip_serializing_if = "Option::is_none")]
    #[option_group]
    pub analysis: Option<AnalysisOptions>,

    #[serde(skip_serializing_if = "Option::is_none")]
    #[option_group]
    pub experimental: Option<ExperimentalOptions>,

    /// Configures how `by run` executes the project.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option_group]
    pub run: Option<RunOptions>,

    /// Configures what `by build` writes, and what a wheel of this project carries.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option_group]
    pub build: Option<BuildOptions>,

    /// Configures how basedpython spells constructs python has no spelling of its own for.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option_group]
    pub lowering: Option<LoweringOptions>,

    /// Configures what the native modules `by compile` builds may assume about the
    /// program that runs them.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option_group]
    pub compile: Option<CompileOptions>,

    /// Configures the parts of the editor experience that type checking does not decide.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option_group]
    pub editor: Option<EditorOptions>,

    /// How long a line may be: the width `by format` wraps lines to, and the length the lint rules
    /// about long lines allow.
    ///
    /// Only basedpython's configuration sets it, a `basedpython.toml` or a `[tool.basedpython]`. It
    /// has no effect in a `ty.toml` or a `[tool.ty]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = "88",
        value_type = "int",
        example = r#"
            line-length = 120
        "#
    )]
    pub line_length: Option<LinterOption<LineLength>>,

    /// How many spaces a level of indentation is, for `by format` and for the width of a tab.
    ///
    /// Only basedpython's configuration sets it, a `basedpython.toml` or a `[tool.basedpython]`. It
    /// has no effect in a `ty.toml` or a `[tool.ty]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = "4",
        value_type = "int",
        example = r#"
            indent-width = 2
        "#
    )]
    pub indent_width: Option<LinterOption<IndentWidth>>,

    /// Configures `by lint`. These are the options of
    /// [ruff's `lint` table](https://docs.astral.sh/ruff/settings/#lint).
    ///
    /// Only basedpython's configuration sets it, a `basedpython.toml` or a `[tool.basedpython]`. It
    /// has no effect in a `ty.toml` or a `[tool.ty]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"{...}"#,
        value_type = "dict",
        scope = "lint",
        example = r#"
            select = ["E", "F", "I"]
        "#
    )]
    pub lint: Option<LinterOption<LintOptions>>,

    /// Configures `by format`. These are the options of
    /// [ruff's `format` table](https://docs.astral.sh/ruff/settings/#format).
    ///
    /// Only basedpython's configuration sets it, a `basedpython.toml` or a `[tool.basedpython]`. It
    /// has no effect in a `ty.toml` or a `[tool.ty]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"{...}"#,
        value_type = "dict",
        scope = "format",
        example = r#"
            quote-style = "single"
        "#
    )]
    pub format: Option<LinterOption<FormatOptions>>,

    /// Override configurations for specific file patterns.
    ///
    /// Each override specifies include/exclude patterns and rule configurations
    /// that apply to matching files. Multiple overrides can match the same file,
    /// with later overrides taking precedence.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option_group]
    pub overrides: Option<OverridesOptions>,
}

/// what a layer of configuration, or an override in it, sets of `by lint` and `by format`
#[derive(Debug, Default)]
pub(crate) struct LinterOptions {
    pub(crate) line_length: Option<LinterOption<LineLength>>,
    pub(crate) indent_width: Option<LinterOption<IndentWidth>>,
    pub(crate) lint: Option<LinterOption<LintOptions>>,
    pub(crate) format: Option<LinterOption<FormatOptions>>,
}

/// the files the patterns of an `include` and an `exclude` choose, as [`build_include_filter`] and
/// [`build_exclude_filter`] read them, for a caller without a database to report mistakes in
fn file_filter(
    include: Option<&Vec<RelativeGlobPattern>>,
    exclude: Option<&Vec<RelativeGlobPattern>>,
    default_excludes: &[&str],
    mut includes: IncludeFilterBuilder,
    project_root: &SystemPath,
    system: &dyn System,
) -> anyhow::Result<IncludeExcludeFilter> {
    match include {
        Some(patterns) => {
            for pattern in patterns {
                let added = pattern
                    .absolute(project_root, system, PortableGlobKind::Include)
                    .and_then(|absolute| Ok(includes.add(&absolute)?));
                added.with_context(|| format!("Invalid include pattern `{pattern}`"))?;
            }
        }
        None => {
            let all = PortableGlobPattern::parse("**", PortableGlobKind::Include)?;
            includes.add(&all.into_absolute(""))?;
        }
    }
    let mut excludes = ExcludeFilterBuilder::new();
    for pattern in default_excludes {
        let pattern = PortableGlobPattern::parse(pattern, PortableGlobKind::Exclude)?;
        excludes.add(&pattern.into_absolute(project_root))?;
    }
    for pattern in exclude.into_iter().flatten() {
        let added = pattern
            .absolute(project_root, system, PortableGlobKind::Exclude)
            .and_then(|absolute| Ok(excludes.add(&absolute)?));
        added.with_context(|| format!("Invalid exclude pattern `{pattern}`"))?;
    }
    Ok(IncludeExcludeFilter::new(
        includes.build()?,
        excludes.build()?,
    ))
}

impl Options {
    pub(crate) fn linter_options(&self) -> LinterOptions {
        LinterOptions {
            line_length: self.line_length.clone(),
            indent_width: self.indent_width.clone(),
            lint: self.lint.clone(),
            format: self.format.clone(),
        }
    }

    /// whether it sets anything of `by lint` or `by format`, for the project or in an override
    pub(crate) fn configures_linter(&self) -> bool {
        self.line_length.is_some()
            || self.indent_width.is_some()
            || self.lint.is_some()
            || self.format.is_some()
            || self.overrides.as_ref().is_some_and(|overrides| {
                overrides.iter().any(|section| section.configures_linter())
            })
    }

    /// the files `src` says are the project's
    pub(crate) fn source_filter(
        &self,
        project_root: &SystemPath,
        system: &dyn System,
    ) -> anyhow::Result<IncludeExcludeFilter> {
        let src = self.src.or_default();
        file_filter(
            src.include.as_deref(),
            src.exclude.as_deref(),
            DEFAULT_SRC_EXCLUDES,
            IncludeFilterBuilder::new(),
            project_root,
            system,
        )
    }

    /// the directories the project's own modules are imported from: `environment.root`, or else
    /// those its layout has and its root
    pub(crate) fn first_party_roots(
        &self,
        project_root: &SystemPath,
        project_name: &str,
        system: &dyn System,
    ) -> Vec<SystemPathBuf> {
        if let Some(roots) = self
            .environment
            .as_ref()
            .and_then(|environment| environment.root.as_ref())
        {
            return roots
                .iter()
                .map(|root| root.absolute(project_root, system))
                .collect();
        }
        let mut roots = layout_module_roots(project_root, project_name, system);
        roots.push(project_root.to_path_buf());
        roots
    }

    /// Translates an explicit uv mode into ty configuration overrides.
    pub fn from_uv_mode(mode: Option<RangedValue<UseUv>>) -> Self {
        Self {
            project_manager: mode.map(|mode| ProjectManagerOptions {
                project: Some(mode.clone().map_value(|mode| match mode {
                    UseUv::On => ProjectManager::Uv,
                    UseUv::Off | UseUv::Scripts => ProjectManager::None,
                })),
                script: Some(mode.map_value(|mode| match mode {
                    UseUv::On | UseUv::Scripts => ScriptProjectManager::Uv,
                    UseUv::Off => ScriptProjectManager::None,
                })),
            }),
            ..Self::default()
        }
    }

    /// Whether these options explicitly select uv for project discovery.
    pub(crate) fn project_uses_uv(&self) -> Option<bool> {
        self.project_manager
            .as_ref()?
            .project
            .as_ref()
            .map(|manager| **manager == ProjectManager::Uv)
    }

    pub(crate) fn script_project_manager(&self) -> Option<&RangedValue<ScriptProjectManager>> {
        self.project_manager.as_ref()?.script.as_ref()
    }

    pub(crate) fn script_uses_uv(&self) -> Option<bool> {
        self.script_project_manager()
            .map(|manager| **manager == ScriptProjectManager::Uv)
    }

    pub fn from_toml_str(content: &str, source: ValueSource) -> Result<Self, TyTomlError> {
        let _guard = ValueSourceGuard::new(source, true);
        let mut options: Self = toml::from_str(content)?;
        options.order_rule_selectors(ty_python_semantic::default_lint_registry());
        Ok(options)
    }

    /// Infers the Python version from `requires-python` unless it was configured explicitly.
    pub(crate) fn apply_requires_python(
        &mut self,
        requires_python: Option<&RangedValue<VersionSpecifiers>>,
    ) -> Result<(), ResolveRequiresPythonError> {
        if self
            .environment
            .as_ref()
            .is_some_and(|environment| environment.python_version.is_some())
        {
            return Ok(());
        }

        if let Some(requires_python) = requires_python
            && let Some(python_version) = resolve_requires_python_lower_bound(requires_python)?
        {
            self.environment.get_or_insert_default().python_version = Some(python_version);
        }

        Ok(())
    }

    /// Sorts rule selectors according to their precedence.
    ///
    /// From highest to lowest precedence
    /// * normal rule names
    /// * An alias for another rule (the new name wins over the old name)
    /// * `all`
    ///
    /// TOML tables are unordered. Establish the order before merging so an alias in a
    /// higher-precedence table can still override the current name in a lower-precedence table.
    pub(crate) fn order_rule_selectors(&mut self, registry: &LintRegistry) {
        let sort = |rules: &mut Rules| {
            rules.inner.sort_by_cached_key(|name, _| {
                if name.as_str() == "all" {
                    0
                } else if registry.is_alias(name) {
                    1
                } else {
                    2
                }
            });
        };

        if let Some(rules) = &mut self.rules {
            sort(rules);
        }
        if let Some(overrides) = &mut self.overrides {
            for override_option in &mut overrides.0 {
                if let Some(rules) = &mut override_option.rules {
                    sort(rules);
                }
            }
        }
    }

    pub fn deserialize_with<'de, D>(
        source: ValueSource,
        deserializer: D,
        registry: &LintRegistry,
    ) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let _guard = ValueSourceGuard::new(source, false);
        let mut options = Self::deserialize(deserializer)?;
        options.order_rule_selectors(registry);
        Ok(options)
    }

    /// Resolve configured paths and discover defaults according to the project or script context.
    ///
    /// `workspace_members` are the members of the uv workspace the project is rooted at. where
    /// `environment.root` is not configured, each member's layout directories (see
    /// [`layout_module_roots`]) follow the project's own first-party roots, and, where
    /// `environment.package-roots` is not configured either, each member's `src` is a package root
    ///
    /// `source_roots` are first-party roots named outside the configuration, such as an editor's
    /// source roots. they follow every other first-party root, whether or not `environment.root`
    /// is configured, and one that is already a root, or is no directory, is left out
    ///
    /// `user_packages` are searched with the packages of the python environment
    ///
    /// `packaging_environment` is what [`ProjectMetadata::set_packaging_environment`] set
    ///
    /// [`ProjectMetadata::set_packaging_environment`]: super::ProjectMetadata::set_packaging_environment
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn to_program_settings<Strategy: MisconfigurationStrategy>(
        &self,
        context: OptionsContext<'_>,
        project_name: &str,
        workspace_members: &[WorkspaceMember],
        source_roots: &[SystemPathBuf],
        user_packages: Option<&UserPackages>,
        packaging_environment: Option<&PackagingEnvironment>,
        system: &dyn System,
        vendored: &VendoredFileSystem,
        strategy: &Strategy,
    ) -> Result<
        (ProgramSettings, Vec<ProgramSettingsDiagnostic>),
        Strategy::Error<ToProgramSettingsError>,
    > {
        let mut diagnostics = Vec::new();
        let environment = self.environment.or_default();
        // a configured `environment.root` names every first-party root, members' included
        let workspace_members = if environment.root.is_some() {
            &[]
        } else {
            workspace_members
        };

        let configured_python_version = environment
            .python_version
            .as_ref()
            .map(python_version_from_config);
        let python_platform = environment
            .python_platform
            .as_deref()
            .cloned()
            .unwrap_or_else(|| {
                let default = PythonPlatform::default();
                tracing::info!("Defaulting to python-platform `{default}`");
                default
            });

        // Scripts with uv enabled use only their own environment, even before sync or after
        // sync fails. The setting does not affect environment discovery for the project.
        let allow_environment_fallback =
            !matches!(context, OptionsContext::Script(_)) || self.script_uses_uv() != Some(true);
        let python_environment = match self.python_environment(context.configuration_root(), system)
        {
            configured if packaging_environment.is_some() => {
                // an environment that is not there yet is no error: a fresh checkout and an
                // unpacked source distribution have none, and the build has its own. nor is one
                // that happens to be active the project's
                let own = match configured {
                    Ok(None) => context.project_root().map_or(Ok(None), |root| {
                        PythonEnvironment::new(
                            root.join(".venv"),
                            SysPrefixPathOrigin::LocalVenv,
                            system,
                        )
                        .map(Some)
                    }),
                    configured => configured,
                };
                Ok(own
                    .unwrap_or_else(|error| {
                        tracing::debug!("Packaging without the project's environment: {error}");
                        None
                    })
                    // nor one that is only half made, with no directory for packages yet
                    .filter(|own| own.site_packages_paths(system).is_ok()))
            }
            Ok(None) if allow_environment_fallback => {
                PythonEnvironment::discover(context.project_root(), system)
                    .map_err(ToProgramSettingsError::PythonEnvironmentDiscovery)
            }
            configured => configured.map_err(ToProgramSettingsError::PythonEnvironment),
        };

        let python_environment_error = match &python_environment {
            Err(ToProgramSettingsError::PythonEnvironment(error)) => Some(PythonEnvironmentError {
                message: error.to_string().into(),
                last_usable: None,
            }),
            _ => None,
        };

        // If in safe-mode, fallback to None if this fails instead of erroring.
        let python_environment = strategy
            .fallback_opt(python_environment, |_| {
                tracing::debug!("Default settings failed to discover local Python environment");
            })?
            .flatten();

        let self_environment = if let Some(packaging) = packaging_environment {
            // ahead of the project's own environment, which can be older than what the project
            // declares: `uv sync` builds the project before it updates the environment
            Some((
                SitePackagesPaths::from_directories(&packaging.directories, system),
                true,
            ))
        } else if allow_environment_fallback {
            self_environment_search_paths(
                python_environment
                    .as_ref()
                    .map(ty_python_semantic::PythonEnvironment::origin)
                    .cloned(),
                system,
            )
        } else {
            None
        };

        let site_packages_paths = if let Some(python_environment) = python_environment.as_ref() {
            let site_packages_paths = python_environment
                .site_packages_paths(system)
                .map(|paths| match user_packages {
                    Some(user_packages) => paths.with_user_packages(user_packages, system),
                    None => paths,
                })
                .map_err(ToProgramSettingsError::SitePackagesDiscovery);
            let site_packages_paths = strategy.fallback(site_packages_paths, |_| {
                tracing::debug!("Default settings failed to discover site-packages directory");
                SitePackagesPaths::default()
            })?;
            match self_environment {
                // When ty is installed in a virtual environment (e.g., `uvx --with ...`),
                // the self-environment takes priority over the discovered environment.
                Some((self_site_packages, true)) => {
                    self_site_packages.concatenate(site_packages_paths)
                }
                // When ty is installed in a system Python, do not include the system
                // Python's site-packages if there's a discovered project environment.
                Some((_, false)) | None => site_packages_paths,
            }
        } else {
            tracing::debug!("No virtual environment found");
            self_environment.map_or_default(|(paths, _)| paths)
        };

        let real_stdlib_path = python_environment.as_ref().and_then(|python_environment| {
            // For now this is considered non-fatal, we don't Need this for anything.
            python_environment
                .real_stdlib_path(system)
                .map_err(|err| {
                    tracing::info!(
                        "No real stdlib found, stdlib goto-definition \
                        may have degraded quality: {err}"
                    );
                })
                .ok()
        });

        let python_version = configured_python_version
            .map(PythonVersionResolution::Configured)
            .or_else(|| {
                let inferred_python_version = python_environment
                    .as_ref()
                    .and_then(|python_environment| {
                        python_environment.python_version_from_metadata()
                    })
                    .cloned()
                    .or_else(|| match packaging_environment {
                        Some(packaging) => Some(PythonVersionWithSource {
                            version: packaging.python_version,
                            source: PythonVersionSource::Cli,
                        }),
                        None => site_packages_paths.python_version_from_layout(),
                    });

                inferred_python_version.map(PythonVersionResolution::Inferred)
            })
            .and_then(|resolution| resolution.into_program_version(&mut diagnostics))
            .unwrap_or_default();

        let configured_package_roots: Vec<(&RelativePathBuf, SystemPathBuf)> = environment
            .package_roots
            .iter()
            .flatten()
            .map(|root| (root, root.absolute(context.configuration_root(), system)))
            .collect();
        let package_roots: Vec<SystemPathBuf> = match &environment.package_roots {
            Some(_) => configured_package_roots
                .iter()
                .map(|(_, root)| root.clone())
                .collect(),
            // a script has no module roots unless it names some, and so no package roots either.
            // the project's own `src` is the setting's default, while a member's is one only
            // where the member has one
            None => {
                let mut roots: Vec<SystemPathBuf> = context
                    .project_root()
                    .map(|root| root.join(DEFAULT_PACKAGE_ROOT))
                    .into_iter()
                    .collect();
                for root in workspace_members
                    .iter()
                    .map(|member| member.path.join(DEFAULT_PACKAGE_ROOT))
                {
                    if system.is_directory(&root) && !roots.contains(&root) {
                        roots.push(root);
                    }
                }
                roots
            }
        };
        let configured_namespace_packages: Vec<(&RelativePathBuf, SystemPathBuf)> = environment
            .namespace_packages
            .iter()
            .flatten()
            .map(|package| {
                (
                    package,
                    package.absolute(context.configuration_root(), system),
                )
            })
            .collect();

        let search_paths = strategy.map_err(
            self.to_search_paths(
                context,
                project_name,
                workspace_members,
                source_roots,
                python_environment
                    .as_ref()
                    .map(PythonEnvironment::python_path)
                    .unwrap_or_default(),
                site_packages_paths,
                real_stdlib_path,
                package_roots.clone(),
                configured_namespace_packages
                    .iter()
                    .map(|(_, package)| package.clone())
                    .collect(),
                system,
                vendored,
                strategy,
            ),
            ToProgramSettingsError::SearchPaths,
        )?;

        // a package root that is no module root lays nothing out, and a namespace package that
        // is no directory below a package root would be one already
        for (configured, root) in &configured_package_roots {
            if !search_paths
                .project_first_party_roots()
                .any(|module_root| module_root == root.as_path())
            {
                diagnostics.push(ProgramSettingsDiagnostic::InvalidPackageRoot(
                    (*configured).clone(),
                ));
            }
        }
        for (configured, package) in &configured_namespace_packages {
            if !package_roots
                .iter()
                .any(|root| names_package_directory(system, root, package))
            {
                diagnostics.push(ProgramSettingsDiagnostic::InvalidNamespacePackage(
                    (*configured).clone(),
                ));
            } else if let Some(initializer) = PACKAGE_INITIALIZERS
                .iter()
                .find(|initializer| system.is_file(&package.join(initializer)))
            {
                diagnostics.push(ProgramSettingsDiagnostic::InitializedNamespacePackage(
                    (*configured).clone(),
                    initializer,
                ));
            }
        }

        tracing::info!(
            "Python version: Python {python_version}, platform: {python_platform}",
            python_version = python_version.version
        );

        Ok((
            ProgramSettings {
                python_version,
                python_platform,
                search_paths,
                python_environment: match python_environment_error {
                    Some(error) => Err(error),
                    None => Ok(python_environment),
                },
            },
            diagnostics,
        ))
    }

    /// Resolve the configured Python environment. Return `None` if no path was configured.
    pub(crate) fn python_environment(
        &self,
        configuration_root: &SystemPath,
        system: &dyn System,
    ) -> Result<Option<PythonEnvironment>, SitePackagesDiscoveryError> {
        let environment = self.environment.or_default();
        let Some(python_path) = environment.python.as_ref() else {
            return Ok(None);
        };

        let origin = match python_path.source() {
            ValueSource::Cli => SysPrefixPathOrigin::PythonCliFlag,
            ValueSource::File(path) => {
                SysPrefixPathOrigin::ConfigFileSetting(path.clone(), python_path.range())
            }
            ValueSource::ScriptMetadata(_) => SysPrefixPathOrigin::ScriptMetadataSetting,
            ValueSource::Editor => SysPrefixPathOrigin::Editor,
            ValueSource::UvMetadata => SysPrefixPathOrigin::UvMetadata,
        };

        PythonEnvironment::new(
            python_path.absolute(configuration_root, system),
            origin,
            system,
        )
        .map(Some)
    }

    #[expect(clippy::too_many_arguments)]
    fn to_search_paths<Strategy: MisconfigurationStrategy>(
        &self,
        context: OptionsContext<'_>,
        project_name: &str,
        workspace_members: &[WorkspaceMember],
        source_roots: &[SystemPathBuf],
        environment_python_path: &[SystemPathBuf],
        site_packages_paths: SitePackagesPaths,
        real_stdlib_path: Option<SystemPathBuf>,
        package_roots: Vec<SystemPathBuf>,
        namespace_packages: Vec<SystemPathBuf>,
        system: &dyn System,
        vendored: &VendoredFileSystem,
        strategy: &Strategy,
    ) -> Result<SearchPaths, Strategy::Error<SearchPathSettingsError>> {
        let environment = self.environment.or_default();

        let environment_roots = if let Some(roots) = environment.root.as_deref() {
            roots
                .iter()
                .map(|root| root.absolute(context.configuration_root(), system))
                .collect()
        } else {
            let project_root = context.configuration_root();
            let mut roots = layout_module_roots(project_root, project_name, system);
            // The project root is always included, and should always come after its own layout
            // directories (such as `./src`, `./<project-name>`, and/or `./python`)
            roots.push(project_root.to_path_buf());
            // then each uv workspace member's layout directories, in uv's order, so an earlier
            // member shadows a later one. a member's own directory is not a root: it holds the
            // member's `pyproject.toml`, `tests` and the like rather than its modules
            for member in workspace_members {
                for root in layout_module_roots(&member.path, &member.name, system) {
                    if roots.contains(&root) {
                        continue;
                    }
                    tracing::debug!(
                        "Including `{root}`, a layout root of uv workspace member `{name}`, \
                        in the first-party search paths",
                        name = member.name
                    );
                    roots.push(root);
                }
            }
            roots
        };
        let source_roots = added_source_roots(
            &environment_roots,
            source_roots,
            context.configuration_root(),
            system,
        );

        // collect the existing site packages
        let extra_paths: Vec<SystemPathBuf> = environment
            .extra_paths
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|path| path.absolute(context.configuration_root(), system))
            .collect();

        // read all the paths off the PYTHONPATH environment variable, check
        // they exist as a directory, and keep them as search paths after the extra paths,
        // as they should be checked before site-packages just like python
        // interpreter does
        let mut python_path = Vec::new();
        if let Ok(variable) = system.env_var(EnvVars::PYTHONPATH) {
            for path in std::env::split_paths(variable.as_str()) {
                let path = match SystemPathBuf::from_path_buf(path) {
                    Ok(path) => path,
                    Err(path) => {
                        tracing::debug!(
                            "Skipping `{path}` listed in `PYTHONPATH` \
                            because the path is not valid UTF-8",
                            path = path.display()
                        );
                        continue;
                    }
                };

                let abspath = SystemPath::absolute(path, system.current_directory());

                if !system.is_directory(&abspath) {
                    tracing::debug!(
                        "Skipping `{abspath}` listed in `PYTHONPATH` \
                        because the path doesn't exist or isn't a directory"
                    );
                    continue;
                }

                tracing::debug!(
                    "Adding `{abspath}` from the `PYTHONPATH` environment variable \
                    to the search paths"
                );

                python_path.push(abspath);
            }
        }
        // as the programs of an environment of another machine are given it there
        for path in environment_python_path {
            if system.is_directory(path) {
                python_path.push(path.clone());
            } else {
                tracing::debug!(
                    "Skipping `{path}`, a `python-path` of the python environment, \
                    because the path doesn't exist or isn't a directory"
                );
            }
        }

        let python_path = python_path_as_spelled(
            &python_path,
            environment_roots.iter().chain(&source_roots),
            context.configuration_root(),
            system,
        );

        let settings = SearchPathSettings {
            extra_paths,
            python_path,
            src_roots: environment_roots,
            source_roots,
            custom_typeshed: environment
                .typeshed
                .as_ref()
                .map(|path| path.absolute(context.configuration_root(), system)),
            site_packages_paths: site_packages_paths.into_vec(),
            real_stdlib_path,
            package_roots,
            namespace_packages,
        };

        settings.to_search_paths(system, vendored, strategy)
    }

    pub(crate) fn to_settings<Strategy: MisconfigurationStrategy>(
        &self,
        db: &dyn Db,
        context: OptionsContext<'_>,
        strategy: &Strategy,
    ) -> Result<(Settings, Vec<OptionDiagnostic>), Strategy::Error<ToSettingsError>> {
        let mut diagnostics = Vec::new();
        let preset = self.type_checking_preset();
        let defaults = SettingsDefaults {
            preset,
            compatibility: self.compatibility(),
        };
        let rules = self.to_rule_selection(db, defaults, &mut diagnostics);

        let terminal_options = self.terminal.or_default();
        let terminal = TerminalSettings {
            output_format: terminal_options
                .output_format
                .as_deref()
                .copied()
                .unwrap_or_default(),
            error_on_warning: terminal_options.error_on_warning.unwrap_or(true),
        };

        let src_options = self.src.or_default();

        let src = src_options
            .to_settings(db, context.configuration_root(), &mut diagnostics)
            .map_err(|err| ToSettingsError {
                diagnostic: err,
                output_format: terminal.output_format,
                color: colored::control::SHOULD_COLORIZE.should_colorize(),
            });
        let src = strategy.fallback(src, |_| SrcSettings::default(context.configuration_root()))?;

        let build = self
            .build
            .or_default()
            .to_settings(db, context.configuration_root(), &mut diagnostics)
            .map_err(|err| ToSettingsError {
                diagnostic: err,
                output_format: terminal.output_format,
                color: colored::control::SHOULD_COLORIZE.should_colorize(),
            });
        let build = strategy.fallback(build, |_| {
            BuildSettings::default(context.configuration_root())
        })?;

        let mut analysis_diagnostics = Vec::new();
        let analysis = self.analysis.or_default().to_settings(
            db,
            defaults,
            AnalysisOptionsContext::TopLevel,
            &mut analysis_diagnostics,
        );

        let analysis_result: Result<_, ToSettingsError> =
            if let Some(diagnostic) = analysis_diagnostics.into_iter().next() {
                Err(ToSettingsError {
                    diagnostic: Box::new(diagnostic),
                    output_format: terminal.output_format,
                    color: colored::control::SHOULD_COLORIZE.should_colorize(),
                })
            } else {
                Ok(analysis)
            };
        let analysis = strategy.fallback(analysis_result, |_| AnalysisSettings {
            compatibility: defaults.compatibility,
            ..AnalysisSettings::from_preset(preset)
        })?;

        let experimental = self.experimental.or_default().to_settings();

        let overrides = self
            .to_overrides_settings(db, context.configuration_root(), defaults, &mut diagnostics)
            .map_err(|err| ToSettingsError {
                diagnostic: err,
                output_format: terminal.output_format,
                color: colored::control::SHOULD_COLORIZE.should_colorize(),
            });
        let overrides = strategy.fallback(overrides, |_| Vec::new())?;

        let editor = EditorSettings::new(
            self.editor
                .as_ref()
                .and_then(|editor| editor.common_aliases.as_ref())
                .into_iter()
                .flat_map(CommonAliases::iter),
        );

        let settings = Settings {
            baseline: self
                .baseline
                .as_ref()
                .map(|path| path.absolute(context.configuration_root(), db.system())),
            rules: Arc::new(rules),
            terminal,
            src,
            build,
            analysis,
            experimental,
            editor,
            overrides,
        };

        Ok((settings, diagnostics))
    }

    /// The preset the project's other settings start from.
    fn type_checking_preset(&self) -> TypeCheckingPreset {
        self.configured_type_checking_preset().unwrap_or_default()
    }

    /// The preset this layer of configuration sets, if it sets one.
    fn configured_type_checking_preset(&self) -> Option<TypeCheckingPreset> {
        self.type_checking_preset.as_deref().copied()
    }

    /// Whether the project writes its python for other python tools to read, which some rules'
    /// defaults follow.
    fn compatibility(&self) -> bool {
        self.configured_compatibility().unwrap_or_default()
    }

    /// Whether this layer of configuration sets `lowering.compatibility`, and to what.
    fn configured_compatibility(&self) -> Option<bool> {
        self.lowering
            .as_ref()
            .and_then(|lowering| lowering.compatibility.as_deref().copied())
    }

    #[must_use]
    pub(crate) fn to_rule_selection(
        &self,
        db: &dyn Db,
        defaults: SettingsDefaults,
        diagnostics: &mut Vec<OptionDiagnostic>,
    ) -> RuleSelection {
        self.rules
            .or_default()
            .to_rule_selection(db, defaults, diagnostics)
    }

    /// Lint options from one source, such as `ty.toml`, `pyproject.toml`, CLI arguments, or editor settings.
    ///
    /// When resolving project settings, lint each source separately so unknown or renamed rules
    /// are reported even if a higher-priority source overrides them. When resolving a script,
    /// only its inline options need linting because the project already checked the shared sources.
    ///
    /// Checks that depend on the merged settings belong in [`Self::to_settings`].
    pub(crate) fn lint_unmerged(&self, db: &dyn Db) -> Vec<OptionDiagnostic> {
        let mut diagnostics = Vec::new();
        if let Some(rules) = &self.rules {
            rules.lint(db, &mut diagnostics);
        }
        if let Some(overrides) = &self.overrides {
            for section in &overrides.0 {
                // Inline overrides never apply to a script.
                if matches!(section.source(), ValueSource::ScriptMetadata(_)) {
                    continue;
                }
                OverrideOptions::lint(db, section, &mut diagnostics);
            }
        }
        diagnostics
    }

    fn to_overrides_settings(
        &self,
        db: &dyn Db,
        project_root: &SystemPath,
        defaults: SettingsDefaults,
        diagnostics: &mut Vec<OptionDiagnostic>,
    ) -> Result<Vec<Override>, Box<OptionDiagnostic>> {
        let override_options = &**self.overrides.or_default();

        let mut overrides = Vec::with_capacity(override_options.len());

        for override_option in override_options {
            let override_instance = override_option.to_override(
                db,
                project_root,
                defaults,
                self.rules.as_ref(),
                self.analysis.as_ref(),
                diagnostics,
            )?;

            if let Some(value) = override_instance {
                overrides.push(value);
            }
        }

        Ok(overrides)
    }
}

/// What a file's settings start from: the preset, and whether the project writes its python for
/// other tools to read, which decides what the module it is checked as makes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SettingsDefaults {
    pub(crate) preset: TypeCheckingPreset,
    pub(crate) compatibility: bool,
}

impl SettingsDefaults {
    /// The defaults configuration layers decide, each taken from the highest-precedence layer
    /// that sets it. `layers` runs from highest to lowest precedence.
    pub(crate) fn from_layers<'a>(layers: impl IntoIterator<Item = &'a Options>) -> Self {
        let mut preset = None;
        let mut compatibility = None;
        for layer in layers {
            preset = preset.or_else(|| layer.configured_type_checking_preset());
            compatibility = compatibility.or_else(|| layer.configured_compatibility());
        }
        Self {
            preset: preset.unwrap_or_default(),
            compatibility: compatibility.unwrap_or_default(),
        }
    }
}

/// The project or standalone script whose options are being resolved.
#[derive(Clone, Copy, Debug)]
pub(crate) enum OptionsContext<'a> {
    Project(&'a SystemPath),
    /// The directory used to resolve relative settings for the script.
    Script(&'a SystemPath),
}

impl<'a> OptionsContext<'a> {
    fn configuration_root(self) -> &'a SystemPath {
        match self {
            Self::Project(root) | Self::Script(root) => root,
        }
    }

    fn project_root(self) -> Option<&'a SystemPath> {
        match self {
            Self::Project(root) => Some(root),
            Self::Script(_) => None,
        }
    }
}

fn python_version_from_config(
    ranged_version: &RangedValue<SupportedPythonVersion>,
) -> PythonVersionWithSource {
    let source = match ranged_version.source() {
        ValueSource::Cli => PythonVersionSource::Cli,
        ValueSource::File(path) => PythonVersionSource::ConfigFile(PythonVersionFileSource::new(
            path.clone(),
            ranged_version.range(),
        )),
        ValueSource::ScriptMetadata(file) => PythonVersionSource::ScriptMetadata(
            Span::from(*file).with_optional_range(ranged_version.range()),
        ),
        ValueSource::Editor => PythonVersionSource::Editor,
        ValueSource::UvMetadata => {
            unreachable!("uv metadata does not provide a configured Python version")
        }
    };

    PythonVersionWithSource {
        version: PythonVersion::from(**ranged_version),
        source,
    }
}

/// A Python version before unsupported inferred versions are filtered.
#[derive(Eq, PartialEq, Debug, Clone)]
enum PythonVersionResolution {
    /// The Python version was configured directly by the user.
    Configured(PythonVersionWithSource),
    /// The Python version was inferred from the environment.
    Inferred(PythonVersionWithSource),
}

impl PythonVersionResolution {
    fn into_program_version(
        self,
        diagnostics: &mut Vec<ProgramSettingsDiagnostic>,
    ) -> Option<PythonVersionWithSource> {
        match self {
            Self::Configured(python_version) => Some(python_version),
            Self::Inferred(python_version) => {
                if SupportedPythonVersion::try_from(python_version.version).is_ok() {
                    Some(python_version)
                } else {
                    diagnostics.push(ProgramSettingsDiagnostic::UnsupportedInferredPythonVersion(
                        python_version,
                    ));
                    None
                }
            }
        }
    }
}

/// A diagnostic produced while resolving [`ProgramSettings`].
///
/// These diagnostics are kept separate from [`OptionDiagnostic`] while program settings are
/// resolved so that this step does not need access to the database.
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum ProgramSettingsDiagnostic {
    /// The Python version inferred from the environment is newer than ty supports.
    UnsupportedInferredPythonVersion(PythonVersionWithSource),
    /// An `environment.package-roots` entry that is not a module root.
    InvalidPackageRoot(RelativePathBuf),
    /// An `environment.namespace-packages` entry that is not a directory below a package root.
    InvalidNamespacePackage(RelativePathBuf),
    /// An `environment.namespace-packages` entry that holds an initializer, which makes it a
    /// regular package.
    InitializedNamespacePackage(RelativePathBuf, &'static str),
}

impl ProgramSettingsDiagnostic {
    /// Convert this program-settings diagnostic into a diagnostic that can be stored on a project.
    pub fn into_diagnostic(self, db: &dyn Db) -> OptionDiagnostic {
        match self {
            Self::UnsupportedInferredPythonVersion(python_version) => {
                unsupported_inferred_python_version_diagnostic(db, &python_version)
            }
            Self::InvalidPackageRoot(root) => OptionDiagnostic::new(
                DiagnosticId::InvalidPackageRoot,
                format!("`{}` is not a module root", root.path()),
                Severity::Warning,
            )
            .with_source_sub(
                db,
                root.ranged(),
                "package root",
                "environment.package-roots",
                "Expected a module root, `src` or the project root when `environment.root` is \
                 not set, so that the directories below it are modules of the project",
            ),
            Self::InvalidNamespacePackage(package) => OptionDiagnostic::new(
                DiagnosticId::InvalidNamespacePackage,
                format!(
                    "`{}` is not a directory below a package root",
                    package.path()
                ),
                Severity::Warning,
            )
            .with_source_sub(
                db,
                package.ranged(),
                "namespace package",
                "environment.namespace-packages",
                "Expected a directory below one of `environment.package-roots`: anywhere else, a \
                 directory without an initializer is a namespace package already",
            ),
            Self::InitializedNamespacePackage(package, initializer) => OptionDiagnostic::new(
                DiagnosticId::InvalidNamespacePackage,
                format!("`{}` holds an `{initializer}`", package.path()),
                Severity::Warning,
            )
            .with_source_sub(
                db,
                package.ranged(),
                "namespace package",
                "environment.namespace-packages",
                "A directory holding an initializer is a regular package, declared or not: remove \
                 the one or the other",
            ),
        }
    }
}

/// Construct an [`OptionDiagnostic`] to indicate that the inferred Python version is unsupported.
fn unsupported_inferred_python_version_diagnostic(
    db: &dyn Db,
    python_version: &PythonVersionWithSource,
) -> OptionDiagnostic {
    let expected = SupportedPythonVersion::iter()
        .map(|version| format!("`{version}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let fallback = PythonVersion::latest_ty();

    let mut diagnostic = OptionDiagnostic::new(
        DiagnosticId::UnsupportedPythonVersion,
        format!(
            "Ignoring unsupported inferred Python version `{}`; \
            ty will use Python {fallback} instead.",
            python_version.version
        ),
        Severity::Warning,
    )
    .sub(SubDiagnostic::new(
        SubDiagnosticSeverity::Info,
        format!("Expected one of {expected}."),
    ))
    .sub(SubDiagnostic::new(
        SubDiagnosticSeverity::Info,
        "Set `environment.python-version` explicitly to override the inferred version.",
    ));

    diagnostic = match &python_version.source {
        source @ PythonVersionSource::ConfigFile(_) => diagnostic
            .with_annotation(inferred_python_version_source_annotation(db, source))
            .sub(SubDiagnostic::new(
                SubDiagnosticSeverity::Info,
                "The version was inferred from a configuration file.",
            )),
        source @ PythonVersionSource::ScriptMetadata(_) => diagnostic
            .with_annotation(inferred_python_version_source_annotation(db, source))
            .sub(SubDiagnostic::new(
                SubDiagnosticSeverity::Info,
                "The version was inferred from script metadata.",
            )),
        source @ PythonVersionSource::PyvenvCfgFile(_) => diagnostic
            .with_annotation(inferred_python_version_source_annotation(db, source))
            .sub(SubDiagnostic::new(
                SubDiagnosticSeverity::Info,
                "The version was inferred from your virtual environment metadata.",
            )),
        PythonVersionSource::InstallationDirectoryLayout {
            site_packages_parent_dir,
            source,
        } => diagnostic
            .with_annotation(inferred_python_version_source_annotation(
                db,
                &PythonVersionSource::InstallationDirectoryLayout {
                    site_packages_parent_dir: site_packages_parent_dir.clone(),
                    source: source.clone(),
                },
            ))
            .sub(SubDiagnostic::new(
                SubDiagnosticSeverity::Info,
                format!(
                    "The version was inferred from the \
                    `lib/{site_packages_parent_dir}/site-packages` directory layout.",
                ),
            )),
        PythonVersionSource::Cli => diagnostic.sub(SubDiagnostic::new(
            SubDiagnosticSeverity::Info,
            "The version was inferred from the command line.",
        )),
        PythonVersionSource::Editor => diagnostic.sub(SubDiagnostic::new(
            SubDiagnosticSeverity::Info,
            "The version was inferred from your editor.",
        )),
        PythonVersionSource::Default => diagnostic.sub(SubDiagnostic::new(
            SubDiagnosticSeverity::Info,
            "ty fell back to its default Python version.",
        )),
    };

    diagnostic
}

/// Return the site-packages from the environment ty is installed in, as derived from ty's
/// executable.
///
/// If there's an existing environment with an origin that does not allow including site-packages
/// from ty's environment, discovery of ty's environment is skipped and [`None`] is returned.
///
/// Since ty may be executed from an arbitrary non-Python location, errors during discovery of ty's
/// environment are not raised, instead [`None`] is returned.
///
/// Returns a tuple of (`site_packages`, `is_virtual_env`). When the self-environment is a virtual
/// environment (e.g., `uvx --with ...`), it takes priority over other environments.
/// When it's a system Python and there's a project environment (like `.venv`), the system
/// Python's site-packages are excluded entirely.
fn self_environment_search_paths(
    existing_origin: Option<SysPrefixPathOrigin>,
    system: &dyn System,
) -> Option<(SitePackagesPaths, bool)> {
    if existing_origin.is_some_and(|origin| !origin.allows_concatenation_with_self_environment()) {
        return None;
    }

    let Ok(exe_path) = std::env::current_exe() else {
        return None;
    };
    let ty_path = SystemPath::from_std_path(exe_path.as_path())?;

    let environment = PythonEnvironment::new(ty_path, SysPrefixPathOrigin::SelfEnvironment, system)
        .inspect_err(|err| tracing::debug!("Failed to discover ty's environment: {err}"))
        .ok()?;

    let is_virtual_env = environment.is_virtual();

    let search_paths = environment
        .site_packages_paths(system)
        .inspect_err(|err| {
            tracing::debug!("Failed to discover site-packages in ty's environment: {err}");
        })
        .ok()?;

    tracing::debug!("Using site-packages from ty's environment");
    Some((search_paths, is_virtual_env))
}

#[derive(
    Debug,
    Default,
    Clone,
    PartialEq,
    Eq,
    Combine,
    Serialize,
    Deserialize,
    OptionsMetadata,
    get_size2::GetSize,
)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ProjectManagerOptions {
    /// The project manager to use for discovering the project's workspace and Python environment.
    ///
    /// This setting is in preview and may change between ty releases.
    ///
    /// - With `"none"` (the default), ty discovers the project and Python environment itself.
    /// - With `"uv"`, ty uses [uv](https://docs.astral.sh/uv/) to discover the workspace root,
    ///   Python environment, and dependency metadata. The environment must already be synchronized;
    ///   ty does not install project dependencies. uv may update the lockfile. This requires
    ///   uv 0.13.2 or newer.
    ///
    /// An explicit `TY_UV` takes precedence over this setting. If your editor marks the workspace
    /// as untrusted, ty discovers the project without running uv.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#""none""#,
        value_type = r#""uv" | "none""#,
        example = r#"project = "uv""#
    )]
    pub project: Option<RangedValue<ProjectManager>>,

    /// The project manager to use for scripts with PEP 723 inline metadata.
    ///
    /// This setting is in preview and may change between ty releases.
    ///
    /// - With `"none"` (the default), ty looks for imported packages in your Python environment.
    ///   Install any third-party packages the script needs in that environment.
    /// - With `"uv"`, each script gets its own Python environment. ty uses
    ///   [uv](https://docs.astral.sh/uv/) to install the script's declared dependencies there
    ///   and resolves imports from that environment. This requires uv 0.13.2 or newer.
    ///
    /// If a script has an inline `[tool.ty]` table, its `project-manager.script` setting
    /// takes precedence. Otherwise, the script inherits the project's value.
    ///
    /// When checking untrusted code with `ty check`, pass `--config 'project-manager.script="none"'`
    /// to disable script synchronization. To disable both script synchronization and uv workspace
    /// discovery, set the `TY_UV` environment variable to `off`. `TY_UV` takes precedence over
    /// `--config`. If your editor marks the workspace as untrusted, ty disables both automatically.
    ///
    /// `uv check` sets `TY_UV=1`, so it always enables script synchronization.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#""none""#,
        value_type = r#""uv" | "none""#,
        example = r#"script = "uv""#
    )]
    pub script: Option<RangedValue<ScriptProjectManager>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, get_size2::GetSize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub enum ProjectManager {
    /// Discover the project and Python environment without a project manager.
    None,
    /// Discover the workspace, environment, and dependency metadata with uv.
    Uv,
}

impl Combine for ProjectManager {
    fn combine_with(&mut self, _other: Self) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, get_size2::GetSize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub enum ScriptProjectManager {
    /// Use the configured or discovered Python environment. Install the script's dependencies there.
    None,
    /// Use uv to synchronize a dedicated environment with the script's inline dependencies.
    Uv,
}

impl Combine for ScriptProjectManager {
    fn combine_with(&mut self, _other: Self) {}
}

#[derive(
    Debug,
    Default,
    Clone,
    Eq,
    PartialEq,
    Combine,
    Serialize,
    Deserialize,
    OptionsMetadata,
    get_size2::GetSize,
)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct EnvironmentOptions {
    /// The root paths of the project, used for finding first-party modules.
    ///
    /// Accepts a list of directory paths searched in priority order (first has highest priority).
    ///
    /// If left unspecified, ty will try to detect common project layouts and initialize `root` accordingly.
    /// The project root (`.`) is always included. Additionally, the following directories are included
    /// if they exist and are not packages (i.e. they do not contain `__init__.py` or `__init__.pyi` files):
    ///
    /// * `./src`
    /// * `./<project-name>` (if a `./<project-name>/<project-name>` directory exists)
    /// * `./python`
    ///
    /// With uv workspace discovery enabled (`TY_UV`), a project rooted at a uv workspace's root
    /// also includes each workspace member's layout directories, by the same rules, after its
    /// own roots and in the order uv lists the members: the member's `src`, `<member-name>`
    /// and `python` directories. A member's own directory is not included.
    ///
    /// Scripts with inline metadata have no first-party roots by default because they are
    /// single-file programs. Set `root = ["."]` in the script's `[tool.ty.environment]` table
    /// to import sibling modules.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"null"#,
        value_type = "list[str]",
        example = r#"
            # Multiple directories (priority order)
            root = ["./src", "./lib", "./vendor"]
        "#
    )]
    pub root: Option<Vec<RelativePathBuf>>,

    /// Specifies the version of Python that will be used to analyze the source code.
    /// The version should be specified as a string in the format `M.m` where `M` is the major version
    /// and `m` is the minor (e.g. `"3.7"` or `"3.12"`).
    /// If a version is provided, ty will generate errors if the source code makes use of language features
    /// that are not supported in that version.
    ///
    /// ty officially supports type checking code that targets Python 3.10 and later. Python 3.7
    /// through 3.9 can still be selected, but ty may produce false positives or false negatives for
    /// standard-library APIs because its bundled stubs do not fully describe those versions.
    ///
    /// If a version is not specified, ty will try the following techniques in order of preference
    /// to determine a value:
    /// 1. Check for the `project.requires-python` setting in a `pyproject.toml` file
    ///    and use the minimum version from the specified range
    /// 2. Try to infer the version from the configured or automatically discovered Python environment.
    ///    This will often be either a project-local `.venv` or a system interpreter on `PATH`.
    /// 3. Fall back to the default value (see below)
    ///
    /// A script uses its inline `environment.python-version` first, then `requires-python`.
    /// It falls back to the project's version if it has no inline `[tool.ty]` table.
    ///
    /// For some language features, ty can also understand conditionals based on comparisons
    /// with `sys.version_info`. These are commonly found in typeshed, for example,
    /// to reflect the differing contents of the standard library across Python versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#""3.15""#,
        value_type = r#""3.7" | "3.8" | "3.9" | "3.10" | "3.11" | "3.12" | "3.13" | "3.14" | "3.15""#,
        example = r#"
            python-version = "3.12"
        "#
    )]
    pub python_version: Option<RangedValue<SupportedPythonVersion>>,

    /// Specifies the target platform that will be used to analyze the source code.
    /// If specified, ty will understand conditions based on comparisons with `sys.platform`, such
    /// as are commonly found in typeshed to reflect the differing contents of the standard library across platforms.
    /// If `all` is specified, ty will assume that the source code can run on any platform.
    ///
    /// If no platform is specified, ty will use the current platform:
    /// - `win32` for Windows
    /// - `darwin` for macOS
    /// - `android` for Android
    /// - `ios` for iOS
    /// - `linux` for everything else
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"<current-platform>"#,
        value_type = r#""win32" | "darwin" | "android" | "ios" | "linux" | "all" | str"#,
        example = r#"
        # Tailor type stubs and conditionalized type definitions to windows.
        python-platform = "win32"
        "#
    )]
    pub python_platform: Option<RangedValue<PythonPlatform>>,

    /// User-provided paths that should take first priority in module resolution.
    ///
    /// This is an advanced option that should usually only be used for first-party or third-party
    /// modules that are not installed into your Python environment in a conventional way.
    /// Use the `python` option to specify the location of your Python environment.
    ///
    /// This option is similar to mypy's `MYPYPATH` environment variable and pyright's `stubPath`
    /// configuration setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"[]"#,
        value_type = "list[str]",
        example = r#"
            extra-paths = ["./shared/my-search-path"]
        "#
    )]
    pub extra_paths: Option<Vec<RelativePathBuf>>,

    /// The module roots below which a directory holding a basedpython module is a package
    /// without an `__init__.by`.
    ///
    /// Below a package root, a directory holding a basedpython module, at any depth, is a
    /// regular package, and `by build` writes it the empty `__init__.py` python needs. Anywhere
    /// else, a directory needs an initializer of its own to be a regular package, as in python,
    /// so `tests/` and `scripts/` beside `src/` stay folders of modules.
    ///
    /// Each entry has to be a module root (see `root`). For a project without a `src/` layout,
    /// name the project root, `"."`. The linter reads this setting too, so the two agree on
    /// which directories are packages. Scripts with inline metadata have no package roots by
    /// default, as they have no module roots. Where neither this setting nor `root` is set, the
    /// `src` directory of each uv workspace member (see `root`) that has one is a package root
    /// too.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"["src"]"#,
        value_type = "list[str]",
        example = r#"
            package-roots = ["."]
        "#
    )]
    pub package_roots: Option<Vec<RelativePathBuf>>,

    /// Directories below a package root that stay namespace packages.
    ///
    /// A directory named here keeps python's meaning whatever it holds: it is a namespace
    /// package, which python assembles from every directory of that name on the search path, as
    /// it does a plugin directory several distributions add to. `by build` writes it no
    /// `__init__.py`. A directory below it holding a module is still a package of its own.
    ///
    /// A directory with an initializer of its own is a regular package either way.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"[]"#,
        value_type = "list[str]",
        example = r#"
            namespace-packages = ["src/acme/plugins"]
        "#
    )]
    pub namespace_packages: Option<Vec<RelativePathBuf>>,

    /// Optional path to a "typeshed" directory on disk for us to use for standard-library types.
    /// If this is not provided, we will fallback to our vendored typeshed stubs for the stdlib,
    /// bundled as a zip file in the binary
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"null"#,
        value_type = "str",
        example = r#"
            typeshed = "/path/to/custom/typeshed"
        "#
    )]
    pub typeshed: Option<RelativePathBuf>,

    /// Path to your project's Python environment or interpreter.
    ///
    /// ty uses the `site-packages` directory of your project's Python environment
    /// to resolve third-party (and, in some cases, first-party) imports in your code.
    ///
    /// This can be a path to:
    ///
    /// - A Python interpreter, e.g. `.venv/bin/python3`
    /// - A virtual environment directory, e.g. `.venv`
    /// - A system Python [`sys.prefix`] directory, e.g. `/usr`
    ///
    /// If you're using a project management tool such as uv, you should not generally need to
    /// specify this option, as commands such as `uv run` will set the `VIRTUAL_ENV` environment
    /// variable to point to your project's virtual environment. Otherwise, ty looks for an
    /// activated child Conda or Pixi environment, a `.venv` directory in the project root, then
    /// an activated base Conda environment, in that order. ty skips Conda and Pixi environments
    /// that contain no Python interpreter. If none of these environments are found, ty looks for
    /// a `python3` or `python` binary in `PATH`.
    ///
    /// Scripts with inline metadata use their own Python environment. They can use an explicitly
    /// configured environment, an activated environment, or an environment selected by the editor.
    /// Unlike projects, they do not automatically use a `.venv` directory.
    ///
    /// [`sys.prefix`]: https://docs.python.org/3/library/sys.html#sys.prefix
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"null"#,
        value_type = "str",
        example = r#"
            python = "./custom-venv-location/.venv"
        "#
    )]
    pub python: Option<RelativePathBuf>,
}

#[derive(
    Debug,
    Default,
    Clone,
    Eq,
    PartialEq,
    Combine,
    Serialize,
    Deserialize,
    OptionsMetadata,
    get_size2::GetSize,
)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct SrcOptions {
    /// Whether to automatically exclude files that are ignored by `.ignore`,
    /// `.gitignore`, `.git/info/exclude`, and global `gitignore` files.
    /// Enabled by default.
    #[option(
        default = r#"true"#,
        value_type = r#"bool"#,
        example = r#"
            respect-ignore-files = false
        "#
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub respect_ignore_files: Option<bool>,

    /// Whether to exclude files containing PEP 723 inline script metadata.
    ///
    /// ty checks scripts passed explicitly on the command line unless you use `--force-exclude`.
    #[option(
        default = r#"false"#,
        value_type = r#"bool"#,
        example = r#"
            exclude-scripts = true
        "#
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude_scripts: Option<RangedValue<bool>>,

    /// A list of files and directories to check. The `include` option
    /// follows a similar syntax to `.gitignore` but reversed:
    /// Including a file or directory will make it so that it (and its contents)
    /// are type checked.
    ///
    /// - `./src/` matches only a directory
    /// - `./src` matches both files and directories
    /// - `src` matches a file or directory named `src`
    /// - `*` matches any (possibly empty) sequence of characters (except `/`).
    /// - `**` matches zero or more path components when it forms a whole component. For example,
    ///   `src/**/test.py` matches both `src/test.py` and `src/unit/test.py`. In `b**`, the stars
    ///   match only within one component. The `**` must end the component, so `**a` is invalid.
    ///   More than two consecutive stars are also invalid.
    /// - `?` matches one UTF-8 byte except `/`. For example, `?.py` matches `a.py`, and
    ///   `??.py` matches `é.py` because `é` takes two bytes.
    /// - A bracket expression matches one byte from a set or range. For example, `[abc]` matches
    ///   `a`, `b`, or `c`, and `[0-9]` matches an ASCII digit. An unclosed bracket is invalid.
    ///
    /// Relative patterns start at the project root. `src` matches only `<project_root>/src`,
    /// while `**/src` matches at any depth. A leading `/`, as in `/src`, denotes an absolute path.
    ///
    /// `exclude` takes precedence over `include`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"null"#,
        value_type = r#"list[str]"#,
        example = r#"
            include = [
                "src",
                "tests",
            ]
        "#
    )]
    pub include: Option<RangedValue<Vec<RelativeGlobPattern>>>,

    /// A list of file and directory patterns to exclude from type checking.
    ///
    /// Patterns follow a syntax similar to `.gitignore`:
    ///
    /// - `./src/` matches only a directory
    /// - `./src` matches both files and directories
    /// - `src` matches files or directories named `src`
    /// - `*` matches any (possibly empty) sequence of characters (except `/`).
    /// - `**` matches zero or more path components when it forms a whole component. For example,
    ///   `src/**/test.py` matches both `src/test.py` and `src/unit/test.py`. In `b**`, the stars
    ///   match only within one component. The `**` must end the component, so `**a` is invalid.
    ///   More than two consecutive stars are also invalid.
    /// - `?` matches one UTF-8 byte except `/`. For example, `?.py` matches `a.py`, and
    ///   `??.py` matches `é.py` because `é` takes two bytes.
    /// - A bracket expression matches one byte from a set or range. For example, `[abc]` matches
    ///   `a`, `b`, or `c`, and `[0-9]` matches an ASCII digit. An unclosed bracket is invalid.
    /// - `!pattern` negates a pattern (undoes the exclusion of files that would otherwise be excluded)
    ///
    /// Relative patterns start at the project root. `src` matches only `<project_root>/src`,
    /// while `**/src` matches at any depth. A leading `/`, as in `/src`, denotes an absolute path.
    ///
    /// By default, ty excludes commonly ignored directories:
    ///
    /// - `**/.bzr/`
    /// - `**/.direnv/`
    /// - `**/.eggs/`
    /// - `**/.git/`
    /// - `**/.git-rewrite/`
    /// - `**/.hg/`
    /// - `**/.mypy_cache/`
    /// - `**/.nox/`
    /// - `**/.pants.d/`
    /// - `**/.pytype/`
    /// - `**/.ruff_cache/`
    /// - `**/.svn/`
    /// - `**/.tox/`
    /// - `**/.venv/`
    /// - `**/__pypackages__/`
    /// - `**/_build/`
    /// - `**/buck-out/`
    /// - `**/dist/`
    /// - `**/node_modules/`
    /// - `**/venv/`
    ///
    /// and the files Finder and Windows Explorer write into the directories they show, so that
    /// `by build` ships none:
    ///
    /// - `**/.DS_Store`
    /// - `**/Thumbs.db`
    ///
    /// You can override any default exclude by using a negated pattern. For example,
    /// to re-include `dist` use `exclude = ["!dist"]`, or `exclude = ["!**/dist/"]` to
    /// re-include every `dist` directory rather than only the one at the project root, and
    /// `exclude = ["!**/.DS_Store"]` to re-include every `.DS_Store`.
    ///
    /// A negated pattern can only re-include something that is still walked, so it cannot
    /// reach into a directory that is itself excluded. `exclude = ["!dist/generated.py"]`
    /// re-includes nothing, because the walk stops at `dist`. Re-include the directory
    /// first: `exclude = ["!**/dist/", "**/dist/**", "!**/dist/generated.py"]`
    #[option(
        default = r#"null"#,
        value_type = r#"list[str]"#,
        example = r#"
            exclude = [
                "generated",
                "*.proto",
                "tests/fixtures/**",
                "!tests/fixtures/important.py"  # Include this one file
            ]
        "#
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude: Option<RangedValue<Vec<RelativeGlobPattern>>>,
}

impl SrcOptions {
    fn to_settings(
        &self,
        db: &dyn Db,
        project_root: &SystemPath,
        diagnostics: &mut Vec<OptionDiagnostic>,
    ) -> Result<SrcSettings, Box<OptionDiagnostic>> {
        let include = build_include_filter(
            db,
            project_root,
            self.include.as_ref(),
            GlobFilterContext::SrcRoot,
            diagnostics,
        )?;
        let exclude = build_exclude_filter(
            db,
            project_root,
            self.exclude.as_ref(),
            DEFAULT_SRC_EXCLUDES,
            GlobFilterContext::SrcRoot,
            diagnostics,
        )?;
        let files = IncludeExcludeFilter::new(include, exclude);

        Ok(SrcSettings {
            respect_ignore_files: self.respect_ignore_files.unwrap_or(true),
            exclude_scripts: self.exclude_scripts.as_deref().copied().unwrap_or(false),
            files,
        })
    }
}

#[derive(
    Debug, Default, Clone, Eq, PartialEq, Combine, Serialize, Deserialize, Hash, get_size2::GetSize,
)]
#[serde(transparent)]
pub struct Rules {
    /// The rules with their severity. Entries coming later in the map take precedence over
    /// earlier entries (e.g. a `all` selector earlier in the hash map will be overridden
    /// by a specific rule selector coming after it but if `all` is the last selector, then it
    /// overrides even specific rule codes).
    inner: OrderMap<RangedValue<String>, RangedValue<Level>, BuildHasherDefault<FxHasher>>,
}

impl FromIterator<(RangedValue<String>, RangedValue<Level>)> for Rules {
    fn from_iter<T: IntoIterator<Item = (RangedValue<String>, RangedValue<Level>)>>(
        iter: T,
    ) -> Self {
        let mut rules = Self::default();
        for (name, level) in iter {
            // Move repeated selectors to the end so they take precedence over an intervening
            // alias or `all` selector.
            rules.inner.insert_before(rules.inner.len(), name, level);
        }
        rules
    }
}

impl Rules {
    fn lint(&self, db: &dyn Db, diagnostics: &mut Vec<OptionDiagnostic>) {
        let registry = db.lint_registry();
        for name in self.inner.keys() {
            if name.as_str() == "all" {
                continue;
            }
            let diagnostic = match registry.get(name) {
                Ok(lint) if lint.name().as_str() != name.as_str() => OptionDiagnostic::new(
                    DiagnosticId::RenamedRule,
                    format!("Rule `{name}` has been renamed to `{}`", lint.name()),
                    Severity::Warning,
                ),
                Ok(_) => continue,
                // TODO: Add a note if the value was configured on the CLI.
                Err(error) => {
                    let mut diagnostic = OptionDiagnostic::new(
                        DiagnosticId::UnknownRule,
                        error.to_string(),
                        Severity::Warning,
                    );
                    if let Some(info) = error.info() {
                        diagnostic =
                            diagnostic.sub(SubDiagnostic::new(SubDiagnosticSeverity::Info, info));
                    }
                    diagnostic
                }
            };
            diagnostics.push(diagnostic.at(db, name, None));
        }
    }

    /// Convert the rules to a `RuleSelection`, reporting a rule the preset leaves out.
    ///
    /// An unknown or renamed rule is reported by [`Self::lint`], once for each configuration
    /// source that names it, rather than here, where the sources are already merged.
    pub(crate) fn to_rule_selection(
        &self,
        db: &dyn Db,
        defaults: SettingsDefaults,
        diagnostics: &mut Vec<OptionDiagnostic>,
    ) -> RuleSelection {
        let preset = defaults.preset;
        let registry = db.lint_registry();

        // Initialize the selection with the preset's defaults
        let mut selection = RuleSelection::from_preset(registry, preset);

        for (rule_name, level) in &self.inner {
            let source = rule_name.source();
            let lint_source = match source {
                ValueSource::File(_) => LintSource::File,
                ValueSource::ScriptMetadata(_) => LintSource::ScriptMetadata,
                ValueSource::Cli => LintSource::Cli,
                ValueSource::Editor => LintSource::Editor,
                ValueSource::UvMetadata => LintSource::UvMetadata,
            };

            let mut set_lint_level = |lint| {
                if let Ok(severity) = Severity::try_from(**level) {
                    selection.enable(lint, severity, lint_source);
                } else {
                    selection.disable(lint);
                }
            };

            // Handle "all" as a special case - apply the level to all rules
            if rule_name.as_str() == "all" {
                for lint in registry.lints().iter().filter(|lint| preset.includes(lint)) {
                    set_lint_level(*lint);
                }
                continue;
            }

            match registry.get(rule_name) {
                // a rule the preset leaves out doesn't exist as far as the project is concerned,
                // so naming it is the same mistake as naming one that was never declared
                Ok(lint) if !preset.includes(&lint) => {
                    // The file may have been deleted since its configuration was read. In that
                    // case, report the diagnostic without a configuration-file annotation.
                    let file = source.file(db);

                    let diagnostic = OptionDiagnostic::new(
                        DiagnosticId::UnknownRule,
                        format!(
                            "Rule `{rule_name}` is a basedpython rule, which the `{preset}` type checking preset does not include"
                        ),
                        Severity::Warning,
                    );

                    let annotation = file.map(Span::from).map(|span| {
                        Annotation::primary(span.with_optional_range(rule_name.range()))
                    });
                    diagnostics.push(diagnostic.with_annotation(annotation));
                }
                Ok(lint) => set_lint_level(lint),
                // reported by `Self::lint`, for the configuration source that names it
                Err(_) => {}
            }
        }

        selection
    }

    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

/// whether `package` is a directory strictly below `root` that python can import a module through:
/// each component below `root` is an identifier naming a directory, spelt as the file system
/// spells it, since a package is matched by its path exactly
fn names_package_directory(system: &dyn System, root: &SystemPath, package: &SystemPath) -> bool {
    let Ok(relative) = package.strip_prefix(root) else {
        return false;
    };
    let mut directory = root.to_path_buf();
    let mut components = relative.components().peekable();
    if components.peek().is_none() {
        return false;
    }
    components.all(|component| {
        let name = component.as_str();
        let found = is_identifier(name)
            && system.read_directory(&directory).is_ok_and(|mut entries| {
                entries.any(|entry| {
                    entry.is_ok_and(|entry| {
                        entry.file_type().is_directory() && entry.path().file_name() == Some(name)
                    })
                })
            });
        directory.push(name);
        found
    })
}

/// the layout directories ty roots a project at `project_root` in when it configures no
/// `environment.root`: those of `./src`, `./<project-name>` and `./python` that hold the
/// project's modules, in that order. the project root itself is not among them
fn layout_module_roots(
    project_root: &SystemPath,
    project_name: &str,
    system: &dyn System,
) -> Vec<SystemPathBuf> {
    let mut roots = vec![];
    let is_package = |dir: &SystemPath| {
        system.is_file(&dir.join("__init__.py"))
            || system.is_file(&dir.join("__init__.pyi"))
            || system.is_file(&dir.join("__init__.by"))
            || system.is_file(&dir.join("__init__.byi"))
    };

    // Check for `./src` directory (src-layout)
    let src = project_root.join("src");
    if system.is_directory(&src) && !is_package(&src) {
        tracing::debug!("`{src}` is a layout root: a `src` directory that is not a package");
        roots.push(src);
    }

    // Check for `./<project-name>/<project-name>` directory (src-layout with project-named folder)
    // For example, the "src" folder for `psycopg` is called `psycopg` and the python files are in `psycopg/psycopg/_adapters_map.py`
    let project_name_dir = project_root.join(project_name);
    if system.is_directory(&project_name_dir.join(project_name))
        && !is_package(&project_name_dir)
        && !roots.contains(&project_name_dir)
    {
        tracing::debug!(
            "`{project_name_dir}` is a layout root: a `{project_name}` directory that is not a \
            package and holds a `{project_name}` directory"
        );
        roots.push(project_name_dir);
    }

    // Check for `./python` directory (maturin-based rust/python projects)
    // https://github.com/PyO3/maturin/blob/979fe1db42bb9e58bc150fa6fc45360b377288bf/README.md?plain=1#L88-L99
    let python = project_root.join("python");
    if system.is_directory(&python) && !is_package(&python) && !roots.contains(&python) {
        tracing::debug!("`{python}` is a layout root: a `python` directory that is not a package");
        roots.push(python);
    }

    roots
}

/// the first-party roots `source_roots` adds to the `roots` of the project rooted at
/// `project_root`, searched after them, leaving out a directory that is already a root, under any of
/// its names, and a path that is no directory, which is warned of
///
/// a source root inside the project is spelled from `project_root`, whatever name it was given:
/// what lays the project out, and what tells its modules from another's, reads a root as the
/// project's only where it is below the root as the project spells it
fn added_source_roots(
    roots: &[SystemPathBuf],
    source_roots: &[SystemPathBuf],
    project_root: &SystemPath,
    system: &dyn System,
) -> Vec<SystemPathBuf> {
    let mut added = Vec::new();
    if source_roots.is_empty() {
        return added;
    }
    let canonical = |path: &SystemPath| canonical_or_given(path, system);
    let canonical_project_root = canonical(project_root);
    let mut directories: Vec<SystemPathBuf> = roots.iter().map(|root| canonical(root)).collect();
    for root in source_roots {
        if !system.is_directory(root) {
            tracing::warn!(
                "Skipping source root `{root}` because the path doesn't exist or isn't a directory"
            );
            continue;
        }
        let directory = canonical(root);
        if directories.contains(&directory) {
            continue;
        }
        let root = spelled_from_project_root(&directory, &canonical_project_root, project_root)
            .unwrap_or_else(|| root.clone());
        tracing::debug!("Including source root `{root}` in the first-party search paths");
        directories.push(directory);
        added.push(root);
    }
    added
}

/// the directories `python_path` of `PYTHONPATH`, each as the files in it are named: one of the
/// project from `project_root`, as [`added_source_roots`] spells it, and one elsewhere that is one
/// of `roots` as that root is. any other is its canonical path, which the files of an editable
/// install are named by too
fn python_path_as_spelled<'a>(
    python_path: &[SystemPathBuf],
    roots: impl Iterator<Item = &'a SystemPathBuf>,
    project_root: &SystemPath,
    system: &dyn System,
) -> Vec<SystemPathBuf> {
    if python_path.is_empty() {
        return Vec::new();
    }
    let canonical_project_root = canonical_or_given(project_root, system);
    let roots: Vec<_> = roots
        .map(|root| (canonical_or_given(root, system), root))
        .collect();
    python_path
        .iter()
        .map(|path| {
            let directory = canonical_or_given(path, system);
            spelled_from_project_root(&directory, &canonical_project_root, project_root)
                .or_else(|| {
                    roots
                        .iter()
                        .find(|(canonical, _)| *canonical == directory)
                        .map(|(_, root)| (*root).clone())
                })
                .unwrap_or(directory)
        })
        .collect()
}

fn canonical_or_given(path: &SystemPath, system: &dyn System) -> SystemPathBuf {
    system
        .canonicalize_path(path)
        .unwrap_or_else(|_| path.to_path_buf())
}

/// the canonical `directory` as the project rooted at `project_root` spells it, `None` for one
/// outside the project
///
/// that is the directory's own name below the project, as the disk has it, rather than one it was
/// given: a symlink inside the project, or another letter case on a disk that ignores case, names
/// a directory of the project that `project_root` does not prefix
fn spelled_from_project_root(
    directory: &SystemPath,
    canonical_project_root: &SystemPath,
    project_root: &SystemPath,
) -> Option<SystemPathBuf> {
    let below = directory.strip_prefix(canonical_project_root).ok()?;
    Some(if below.as_str().is_empty() {
        project_root.to_path_buf()
    } else {
        project_root.join(below)
    })
}

/// the module root below which a directory holding a basedpython module is a package, unless
/// `environment.package-roots` says otherwise
const DEFAULT_PACKAGE_ROOT: &str = "src";

/// Default exclude patterns for src options.
pub(crate) const DEFAULT_SRC_EXCLUDES: &[&str] = &[
    "**/.bzr/",
    "**/.direnv/",
    "**/.eggs/",
    "**/.git/",
    "**/.git-rewrite/",
    "**/.hg/",
    "**/.mypy_cache/",
    "**/.nox/",
    "**/.pants.d/",
    "**/.pytype/",
    "**/.ruff_cache/",
    "**/.svn/",
    "**/.tox/",
    "**/.venv/",
    "**/__pypackages__/",
    "**/_build/",
    "**/buck-out/",
    "**/dist/",
    "**/node_modules/",
    "**/venv/",
    // basedpython: a file manager writes these into any directory it shows, and `by build` lays out
    // every file `src.exclude` leaves in. only names nobody gives a file of their own belong here: a
    // pattern such as `*~`, or a name such as `desktop.ini`, would drop a file a project means to ship
    "**/.DS_Store",
    "**/Thumbs.db",
];

/// Helper function to build an include filter from patterns with proper error handling.
fn build_include_filter(
    db: &dyn Db,
    project_root: &SystemPath,
    include_patterns: Option<&RangedValue<Vec<RelativeGlobPattern>>>,
    context: GlobFilterContext,
    diagnostics: &mut Vec<OptionDiagnostic>,
) -> Result<IncludeFilter, Box<OptionDiagnostic>> {
    let system = db.system();
    let mut includes = match context {
        // basedpython: the build walk descends into a directory its include may match
        GlobFilterContext::SrcRoot | GlobFilterContext::Build => IncludeFilterBuilder::new(),
        GlobFilterContext::Overrides => IncludeFilterBuilder::files_only(),
    };

    if let Some(include_patterns) = include_patterns {
        if include_patterns.is_empty() {
            // An override with an empty include `[]` won't match any files.
            let mut diagnostic = OptionDiagnostic::new(
                DiagnosticId::EmptyInclude,
                "Empty include matches no files".to_string(),
                Severity::Warning,
            )
            .sub(SubDiagnostic::new(
                SubDiagnosticSeverity::Info,
                "Remove the `include` option to match all files \
                or add a pattern to match specific files",
            ));

            // Add source annotation if we have source information
            if let Some(file) = include_patterns.source().file(db) {
                let annotation = Annotation::primary(
                    Span::from(file).with_optional_range(include_patterns.range()),
                )
                .message("This `include` list is empty");
                diagnostic = diagnostic.with_annotation(Some(annotation));
            }

            diagnostics.push(diagnostic);
        }

        for pattern in include_patterns {
            pattern
                .absolute(project_root, system, PortableGlobKind::Include)
                .and_then(|include| Ok(includes.add(&include)?))
                .map_err(|err| {
                    let diagnostic = OptionDiagnostic::new(
                        DiagnosticId::InvalidGlob,
                        format!("Invalid include pattern `{pattern}`: {err}"),
                        Severity::Error,
                    );

                    diagnostic.with_source_sub(
                        db,
                        pattern.value(),
                        "pattern",
                        context.include_name(),
                        err,
                    )
                })?;
        }
    } else {
        includes
            .add(
                &PortableGlobPattern::parse("**", PortableGlobKind::Include)
                    .unwrap()
                    .into_absolute(""),
            )
            .unwrap();
    }

    includes.build().map_err(|_| {
        let diagnostic = OptionDiagnostic::new(
            DiagnosticId::InvalidGlob,
            format!(
                "The `{}` patterns resulted in a regex that is too large",
                context.include_name()
            ),
            Severity::Error,
        );
        Box::new(diagnostic.sub(SubDiagnostic::new(
            SubDiagnosticSeverity::Info,
            format_args!(
                "Please open an issue at {ISSUE_TRACKER_URL}/new \
                and share the patterns that caused the error.",
            ),
        )))
    })
}

/// Helper function to build an exclude filter from patterns with proper error handling.
fn build_exclude_filter(
    db: &dyn Db,
    project_root: &SystemPath,
    exclude_patterns: Option<&RangedValue<Vec<RelativeGlobPattern>>>,
    default_patterns: &[&str],
    context: GlobFilterContext,
    diagnostics: &mut Vec<OptionDiagnostic>,
) -> Result<ExcludeFilter, Box<OptionDiagnostic>> {
    let system = db.system();
    let mut excludes = ExcludeFilterBuilder::new();

    // Like excludes in a `ty.toml`, default excludes only apply under the project root.
    // An explicit `../sibling/dist` is not excluded by project defaults.
    for pattern in default_patterns {
        PortableGlobPattern::parse(pattern, PortableGlobKind::Exclude)
            .and_then(|exclude| Ok(excludes.add(&exclude.into_absolute(project_root))?))
            .unwrap_or_else(|err| {
                panic!("Expected default exclude to be valid glob but adding it failed with: {err}")
            });
    }

    // Held on to so that, once the filter is built, every negation can be checked against the
    // whole pattern set — including the negations that come after it.
    let mut negations = Vec::new();

    // Add user-specified excludes
    if let Some(exclude_patterns) = exclude_patterns {
        for exclude in exclude_patterns {
            let pattern = exclude
                .absolute(project_root, system, PortableGlobKind::Exclude)
                .and_then(|pattern| {
                    excludes.add(&pattern)?;
                    Ok(pattern)
                })
                .map_err(|err| {
                    let diagnostic = OptionDiagnostic::new(
                        DiagnosticId::InvalidGlob,
                        format!("Invalid exclude pattern `{exclude}`: {err}"),
                        Severity::Error,
                    );

                    diagnostic.with_source_sub(
                        db,
                        exclude.value(),
                        "pattern",
                        context.exclude_name(),
                        err,
                    )
                })?;

            if pattern.is_negated() {
                negations.push((exclude, pattern));
            }
        }
    }

    let filter = excludes.build().map_err(|_| {
        let diagnostic = OptionDiagnostic::new(
            DiagnosticId::InvalidGlob,
            format!(
                "The `{}` patterns resulted in a regex that is too large",
                context.exclude_name()
            ),
            Severity::Error,
        );
        Box::new(diagnostic.sub(SubDiagnostic::new(
            SubDiagnosticSeverity::Info,
            format_args!(
                "Please open an issue at {ISSUE_TRACKER_URL}/new \
                and share the patterns that caused the error.",
            ),
        )))
    })?;

    for (exclude, pattern) in negations {
        let Some(blocked_by) = unreachable_negation_cause(&filter, &pattern) else {
            continue;
        };

        // Paths in a configuration file read better relative to the project they configure.
        let blocked_by_display = blocked_by.strip_prefix(project_root).unwrap_or(blocked_by);

        let mut diagnostic = OptionDiagnostic::new(
            DiagnosticId::UnreachableExcludeNegation,
            format!("Negated pattern `{exclude}` has no effect"),
            Severity::Warning,
        )
        .sub(SubDiagnostic::new(
            SubDiagnosticSeverity::Info,
            format!("`{blocked_by_display}` is excluded, so nothing inside it is ever reached"),
        ));

        if let Some(name) = blocked_by.file_name() {
            diagnostic = diagnostic.sub(SubDiagnostic::new(
                SubDiagnosticSeverity::Info,
                format!("Re-include the directory first by adding `!**/{name}/`"),
            ));
        }

        if let Some(file) = exclude.value().source().file(db) {
            diagnostic = diagnostic.with_annotation(Some(
                Annotation::primary(Span::from(file).with_optional_range(exclude.value().range()))
                    .message("This pattern can never match"),
            ));
        }

        diagnostics.push(diagnostic);
    }

    Ok(filter)
}

/// Returns the excluded directory that stops `negation` from ever re-including anything.
///
/// A negation only takes effect if the walk actually reaches the paths it matches, and the walk
/// stops at the first excluded directory. So the pattern is dead if any directory it has to be
/// reached through is excluded — the shallowest such directory is the one reported, because that
/// is where the walk really stops.
fn unreachable_negation_cause<'a>(
    filter: &ExcludeFilter,
    negation: &'a AbsolutePortableGlobPattern,
) -> Option<&'a SystemPath> {
    negation
        .required_directory()?
        .ancestors()
        .filter(|directory| filter.match_directory(directory, GlobFilterCheckMode::TopDown))
        .last()
}

/// Context for filter operations, used in error messages
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GlobFilterContext {
    /// Source root configuration context
    SrcRoot,
    /// Override configuration context
    Overrides,
    /// Build output configuration context
    Build,
}

impl GlobFilterContext {
    fn include_name(self) -> &'static str {
        match self {
            Self::SrcRoot => "src.include",
            Self::Overrides => "overrides.include",
            Self::Build => "build.include",
        }
    }

    fn exclude_name(self) -> &'static str {
        match self {
            Self::SrcRoot => "src.exclude",
            Self::Overrides => "overrides.exclude",
            Self::Build => "build.exclude",
        }
    }
}

/// The diagnostic output format.
#[derive(
    Debug, Default, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, get_size2::GetSize,
)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub enum OutputFormat {
    /// The default full mode will print "pretty" diagnostics.
    ///
    /// That is, color will be used when printing to a `tty`.
    /// Moreover, diagnostic messages may include additional
    /// context and annotations on the input to help understand
    /// the message.
    #[default]
    Full,
    /// Print diagnostics in a concise mode.
    ///
    /// This will guarantee that each diagnostic is printed on
    /// a single line. Only the most important or primary aspects
    /// of the diagnostic are included. Contextual information is
    /// dropped.
    ///
    /// This may use color when printing to a `tty`.
    Concise,
    /// Print diagnostics in the JSON format expected by GitLab [Code Quality] reports.
    ///
    /// [Code Quality]: https://docs.gitlab.com/ci/testing/code_quality/#code-quality-report-format
    Gitlab,
    /// Print diagnostics in the format used by [GitHub Actions] workflow error annotations.
    ///
    /// [GitHub Actions]: https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-commands#setting-an-error-message
    Github,
    /// Print diagnostics as a JUnit-style XML report.
    #[cfg(feature = "junit")]
    Junit,
    /// Print diagnostics as a [SARIF] report.
    ///
    /// [SARIF]: https://docs.oasis-open.org/sarif/sarif/v2.1.0/sarif-v2.1.0.html
    Sarif,
}

impl OutputFormat {
    /// Returns `true` if this format is intended for users to read directly, in contrast to
    /// machine-readable or structured formats.
    ///
    /// This can be used to check whether information beyond the diagnostics, such as a header or
    /// `Found N diagnostics` footer, should be included.
    pub const fn is_human_readable(&self) -> bool {
        matches!(self, OutputFormat::Full | OutputFormat::Concise)
    }

    /// Display diagnostics in this output format.
    pub fn display<'a>(
        self,
        db: &'a dyn Db,
        config: &'a DisplayDiagnosticConfig,
        diagnostics: &'a [Diagnostic],
    ) -> impl Display + use<'a> {
        let resolver: &'a dyn ruff_db::Db = db;
        fmt::from_fn(move |f| {
            self.display_with(&resolver, db.lint_registry(), config, diagnostics)
                .fmt(f)
        })
    }

    /// basedpython: display diagnostics with paths rendered by `resolver` rather than by the
    /// database, as the project server does to render from where its caller is standing
    pub fn display_with<'a>(
        self,
        resolver: &'a dyn FileResolver,
        registry: &'a LintRegistry,
        config: &'a DisplayDiagnosticConfig,
        diagnostics: &'a [Diagnostic],
    ) -> impl Display + use<'a> {
        fmt::from_fn(move |f| match self {
            Self::Full => FullRenderer::new(resolver, config).render(f, diagnostics),
            Self::Concise => ConciseRenderer::new(resolver, config).render(f, diagnostics),
            Self::Gitlab => GitlabRenderer::new(resolver, config).render(f, diagnostics),
            Self::Github => GithubRenderer::new(resolver, config).render(f, diagnostics),
            #[cfg(feature = "junit")]
            Self::Junit => JunitRenderer::new(resolver, config).render(f, diagnostics),
            Self::Sarif => SarifRenderer::new(
                resolver,
                config,
                registry.rule_metadata(),
                ruff_db::program_version().unwrap_or("Unknown"),
            )
            .render(f, diagnostics),
        })
    }
}

impl Combine for OutputFormat {
    #[inline(always)]
    fn combine_with(&mut self, _other: Self) {}

    #[inline]
    fn combine(self, _other: Self) -> Self {
        self
    }
}

#[derive(
    Debug,
    Default,
    Clone,
    Eq,
    PartialEq,
    Combine,
    Serialize,
    Deserialize,
    OptionsMetadata,
    get_size2::GetSize,
)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct TerminalOptions {
    /// The format to use for printing diagnostic messages.
    ///
    /// Defaults to `full`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"full"#,
        value_type = "full | concise | github | gitlab | junit | sarif",
        example = r#"
            output-format = "concise"
        "#
    )]
    pub output_format: Option<RangedValue<OutputFormat>>,
    /// Use exit code 1, even if all diagnostics only had `warning` severity.
    ///
    /// Defaults to `true`.
    #[option(
        default = r#"true"#,
        value_type = "bool",
        example = r#"
        # Exit with code 0 if all diagnostics had `warning` severity.
        error-on-warning = false
        "#
    )]
    pub error_on_warning: Option<bool>,
}

#[derive(
    Debug,
    Default,
    Clone,
    Eq,
    PartialEq,
    Hash,
    Combine,
    Serialize,
    Deserialize,
    OptionsMetadata,
    get_size2::GetSize,
)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct RunOptions {
    /// The module `by run` executes when no module is given on the command line.
    ///
    /// This is the project's entry point: with it set, `by run` alone transpiles the project and
    /// runs `python -m <main>`, exactly as if the module had been named on the command line. A
    /// module named explicitly always wins.
    ///
    /// The value is a module path, not a file path — `app.cli`, not `app/cli.by`.
    ///
    /// Defaults to `null`, in which case `by run` requires a module argument.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"null"#,
        value_type = "str",
        example = r#"
            main = "app.cli"
        "#
    )]
    pub main: Option<RangedValue<String>>,
}

#[derive(
    Debug,
    Default,
    Clone,
    Eq,
    PartialEq,
    Hash,
    Combine,
    Serialize,
    Deserialize,
    OptionsMetadata,
    get_size2::GetSize,
)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct LoweringOptions {
    /// How a float or complex literal type is spelled in the transpiled python.
    ///
    /// basedpython reads `a: 1.5` as a literal type, and python has no spelling for one:
    /// PEP 586 admits only `None`, `int`, `bool`, `str`, `bytes` and enum members into
    /// `Literal[...]`.
    ///
    /// * `nominal` (the default) writes the type the literal is one of — `a: 1.5` becomes
    ///   `a: float`, `a: 2j` becomes `a: complex`. The precision is lost, and every checker
    ///   that reads the output accepts it.
    /// * `literal` keeps the literal, writing `a: Literal[1.5]`. The precision survives and
    ///   the output still runs, because `typing` does not check what it is handed — but a
    ///   checker reading it reports the argument as invalid.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#""nominal""#,
        value_type = r#""nominal" | "literal""#,
        example = r#"
            float-literals = "literal"
        "#
    )]
    pub float_literals: Option<RangedValue<FloatLiteralLowering>>,

    /// Whether the transpiled python is written for other python tools to read.
    ///
    /// A `protocol` is a base made for the type checker, and by default it lowers onto
    /// basedpython's own runtime base: one that marks the class a protocol and records its
    /// members, has no metaclass, and does nothing else. It is not `typing.Protocol`, so
    /// another checker reading the python doesn't see a protocol there, and a `protocol`
    /// can't extend a `typing` one.
    ///
    /// With `compatibility`, a `protocol` lowers onto `typing.Protocol`, which every checker
    /// reads and which mixes with other `typing` protocols. That is also the base
    /// `runtime_checkable` takes, so it accepts a `protocol` only with `compatibility`.
    ///
    /// A library's build records this in the `by.typed` marker it ships, so a project that
    /// depends on the library reads its `protocol`s as they were built.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"false"#,
        value_type = r#"bool"#,
        example = r#"
            compatibility = true
        "#
    )]
    pub compatibility: Option<RangedValue<bool>>,

    /// Whether an import is deferred until a name it binds is first used.
    ///
    /// By default every module-level `import` and `from ... import` of a `.by` file is
    /// lowered lazily: with the PEP 810 `lazy` keyword on python 3.15 and later, and through
    /// basedpython's runtime before that.
    ///
    /// With `false`, an import runs where it is written, as python runs one. An import
    /// written `lazy` is still deferred, and one written `eager` runs where it is written
    /// either way.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"true"#,
        value_type = r#"bool"#,
        example = r#"
            lazy-imports = false
        "#
    )]
    pub lazy_imports: Option<RangedValue<bool>>,
}

/// How a float or complex literal type reaches the transpiled python.
#[derive(
    Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize, get_size2::GetSize,
)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub enum FloatLiteralLowering {
    /// # Nominal
    ///
    /// The type the literal is one of: `1.5` becomes `float`, `2j` becomes `complex`.
    #[default]
    Nominal,

    /// # Literal
    ///
    /// The literal itself, inside `Literal[...]`. Runs, but no checker accepts it.
    Literal,
}

impl Combine for FloatLiteralLowering {
    fn combine_with(&mut self, _other: Self) {}

    fn combine(self, _other: Self) -> Self {
        self
    }
}

#[derive(
    Debug,
    Default,
    Clone,
    Eq,
    PartialEq,
    Hash,
    Combine,
    Serialize,
    Deserialize,
    OptionsMetadata,
    get_size2::GetSize,
)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct CompileOptions {
    /// Whether a compiled recursion counts its calls against python's recursion limit.
    ///
    /// A compiled call pushes no python frame, so the build counts one wherever the
    /// interpreter would have: on a call that goes round a cycle of compiled calls, on a
    /// compiled method or dunder the interpreter calls, and on each step of a compiled
    /// generator. With the count on, `sys.setrecursionlimit` reaches compiled code and a
    /// recursion raises `RecursionError` at the depth python raises it.
    ///
    /// Turning it off saves the count on each of those calls, which is most of what a
    /// deep recursion costs, and a compiled recursion then runs until the stack is close
    /// to running out instead. A program that lowers the recursion limit, or catches
    /// `RecursionError` at a particular depth, can tell the difference.
    ///
    /// Either way the stack itself is watched, and a recursion too deep for it raises
    /// `RecursionError` rather than crashing.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"true"#,
        value_type = "bool",
        example = r#"
            follow-recursion-limit = false
        "#
    )]
    pub follow_recursion_limit: Option<bool>,

    /// Whether a compiled call to a function defined in the same module goes straight to
    /// the function the module was compiled with.
    ///
    /// Python calls whatever the name holds when the call is made, so by default a compiled
    /// module asks, on each such call, whether the name still holds the function it
    /// published and whether that function's `__code__`, `__defaults__` and
    /// `__kwdefaults__` are still the ones it was published with. A function rebound,
    /// deleted or patched from outside the module — `mock.patch("app.helper")` included —
    /// then reaches the module's own compiled code, as it reaches python's.
    ///
    /// Turning this on skips the question, which is worth the most on code that makes many
    /// small calls. A compiled caller then goes on calling the function the module was
    /// compiled with whatever the name holds, so a program that rebinds, deletes or patches
    /// one of the module's functions, or reassigns its `__code__` or defaults, can tell the
    /// difference. Calls made from python still reach whatever the name holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"false"#,
        value_type = "bool",
        example = r#"
            bind-functions-early = true
        "#
    )]
    pub bind_functions_early: Option<bool>,
}

#[derive(
    Debug,
    Default,
    Clone,
    Eq,
    PartialEq,
    Hash,
    Combine,
    Serialize,
    Deserialize,
    OptionsMetadata,
    get_size2::GetSize,
)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct BuildOptions {
    /// Files to carry into the build output verbatim, in addition to the ones
    /// that are there by default.
    ///
    /// `by build` mirrors the whole module tree: a `.by` file is transpiled, and
    /// every other file — a hand-written `.py`, a `py.typed` marker, a template,
    /// a data file — is copied to the same place in the output. `include` is for
    /// the files that sit *outside* a module root and still belong in the build,
    /// such as a data directory next to `src`.
    ///
    /// The syntax is the same as `src.include`, and paths are anchored to the
    /// project root. `exclude` takes precedence over `include`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"null"#,
        value_type = r#"list[str]"#,
        example = r#"
            include = [
                "assets",
            ]
        "#
    )]
    pub include: Option<RangedValue<Vec<RelativeGlobPattern>>>,

    /// Files to keep out of the build output.
    ///
    /// The syntax is the same as `src.exclude`, and paths are anchored to the
    /// project root. Excluding a `.by` file keeps its transpiled output out of
    /// the build as well.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"null"#,
        value_type = r#"list[str]"#,
        example = r#"
            exclude = [
                "tests",
                "**/*.snapshot",
            ]
        "#
    )]
    pub exclude: Option<RangedValue<Vec<RelativeGlobPattern>>>,

    /// Whether the build output carries the `.by` sources alongside the python
    /// they were transpiled into, with a `by.typed` marker naming them as the
    /// authoritative surface.
    ///
    /// This is what lets one basedpython project depend on another: a downstream
    /// python project reads the transpiled `.py` and is served perfectly, while a
    /// downstream basedpython project reads the `.by` and keeps the declarations
    /// that have no python spelling — `extension` blocks, `raises` clauses,
    /// read-only `let`, sum types.
    ///
    /// Enabled by default. Turn it off to ship python only.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"true"#,
        value_type = "bool",
        example = r#"
            sources = false
        "#
    )]
    pub sources: Option<bool>,

    /// The python versions to build a wheel for, one wheel each.
    ///
    /// `by build --wheels` builds one wheel per version listed and tags each for
    /// the python it was lowered to, so an installer hands every interpreter the
    /// best wheel it can use. A python with no wheel of its own takes the newest
    /// one below it.
    ///
    /// Defaults to every version from the one the project targets up to the
    /// newest this release knows about — which is what `requires-python` already
    /// says the project supports, so most projects need not set this. List them
    /// explicitly to ship fewer.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"null"#,
        value_type = r#"list[str]"#,
        example = r#"
            wheel-versions = ["3.9", "3.13"]
        "#
    )]
    pub wheel_versions: Option<RangedValue<Vec<RangedValue<String>>>>,

    /// The module to read `__version__` from, when `[project]` declares
    /// `dynamic = ["version"]`.
    ///
    /// This is read when a wheel or a source distribution is built, not by the
    /// checker: a version has to be settled before the packaging backend sees the
    /// project, and the place it lives is a `.by` module that backend cannot
    /// read.
    ///
    /// The value is a path relative to the project root.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"null"#,
        value_type = "str",
        example = r#"
            version-from = "src/app/__init__.by"
        "#
    )]
    pub version_from: Option<RangedValue<String>>,

    /// The runtime soundness checks the built python holds.
    ///
    /// The value is `"default"`, `"all"`, which adds the `parameters` checks, `"none"`, or a
    /// list of the positions to check: `"generic-calls"`, `"projections"`, `"iterations"`,
    /// `"assignments"`, `"returns"`, `"arguments"` and `"parameters"`.
    ///
    /// This applies to wheels, editable installs, `by build` and `by compile`. `--soundness` on
    /// the command line takes precedence. `by run` doesn't read it, so a project that ships
    /// without the checks still runs with them there.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#""default""#,
        value_type = r#""default" | "all" | "none" | list[str]"#,
        example = r#"
            soundness = "none"
        "#
    )]
    pub soundness: Option<RangedValue<BuildSoundness>>,
}

/// The runtime soundness checks a build holds: a named set, or the positions checked.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, get_size2::GetSize)]
#[serde(untagged)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub enum BuildSoundness {
    Set(SoundnessSet),
    Positions(Vec<SoundnessPosition>),
}

// written out because a derived untagged enum reports a misspelled name only as matching no
// variant, without the names there are
impl<'de> Deserialize<'de> for BuildSoundness {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SoundnessVisitor;

        impl<'de> Visitor<'de> for SoundnessVisitor {
            type Value = BuildSoundness;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("`default`, `all`, `none`, or a list of positions to check")
            }

            fn visit_str<E: serde::de::Error>(self, name: &str) -> Result<Self::Value, E> {
                SoundnessSet::deserialize(name.into_deserializer())
                    .map(BuildSoundness::Set)
                    .map_err(|_: E| {
                        E::custom(format_args!(
                            "unknown soundness `{name}`, expected `default`, `all`, `none`, or a \
                             list of positions such as `[\"returns\"]`"
                        ))
                    })
            }

            fn visit_seq<A: SeqAccess<'de>>(self, sequence: A) -> Result<Self::Value, A::Error> {
                Vec::deserialize(SeqAccessDeserializer::new(sequence))
                    .map(BuildSoundness::Positions)
            }
        }

        deserializer.deserialize_any(SoundnessVisitor)
    }
}

impl Combine for BuildSoundness {
    fn combine_with(&mut self, _other: Self) {}

    fn combine(self, _other: Self) -> Self {
        self
    }
}

/// A named set of runtime soundness checks.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize, get_size2::GetSize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub enum SoundnessSet {
    /// # Default
    ///
    /// Every position but `parameters`.
    Default,

    /// # All
    ///
    /// Every position, `parameters` among them.
    All,

    /// # None
    ///
    /// No checks.
    None,
}

/// Where a runtime soundness check is made.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize, get_size2::GetSize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub enum SoundnessPosition {
    GenericCalls,
    Projections,
    Iterations,
    Assignments,
    Returns,
    Arguments,
    Parameters,
}

impl BuildOptions {
    fn to_settings(
        &self,
        db: &dyn Db,
        project_root: &SystemPath,
        diagnostics: &mut Vec<OptionDiagnostic>,
    ) -> Result<BuildSettings, Box<OptionDiagnostic>> {
        let include = build_include_filter(
            db,
            project_root,
            self.include.as_ref(),
            GlobFilterContext::Build,
            diagnostics,
        )?;
        // no default patterns of its own: the build is already bounded by
        // `src.exclude`, defaults and all, and applying them a second time here
        // would re-drop whatever a negation there deliberately took back
        let exclude = build_exclude_filter(
            db,
            project_root,
            self.exclude.as_ref(),
            &[],
            GlobFilterContext::Build,
            diagnostics,
        )?;

        Ok(BuildSettings {
            files: IncludeExcludeFilter::new(include, exclude),
            sources: self.sources.unwrap_or(true),
        })
    }
}

#[derive(
    Debug,
    Default,
    Clone,
    Eq,
    PartialEq,
    Combine,
    Serialize,
    Deserialize,
    OptionsMetadata,
    get_size2::GetSize,
)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct EditorOptions {
    /// The modules a name is a common alias of, keyed by the alias.
    ///
    /// A file that writes `np.` before importing anything almost always means numpy, because `np`
    /// is what numpy is conventionally imported as. The editor completes such a name as the module
    /// it names, and accepting one of those completions writes the `import numpy as np` that makes
    /// the name real.
    ///
    /// This adds aliases of your own to the ones ty already knows; an entry whose alias ty knows
    /// replaces it. An alias for a module the project does not have is never offered, so an entry
    /// for a module nobody installed costs nothing.
    ///
    /// Defaults to `{}`, which leaves ty's own aliases as they are.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"{}"#,
        value_type = "dict[str, str]",
        example = r#"
            [tool.ty.editor.common-aliases]
            npt = "numpy.typing"
        "#
    )]
    pub common_aliases: Option<CommonAliases>,
}

/// The modules that names are common aliases of, keyed by the alias.
///
/// A `BTreeMap` rather than a hash map because the order these are offered in should not depend on
/// a hash seed.
#[derive(Debug, Default, Clone, Eq, PartialEq, Serialize, Deserialize, get_size2::GetSize)]
#[serde(transparent)]
pub struct CommonAliases {
    inner: BTreeMap<String, String>,
}

impl CommonAliases {
    /// The configured aliases, each paired with the module it names.
    fn iter(&self) -> impl ExactSizeIterator<Item = (&str, &str)> {
        self.inner
            .iter()
            .map(|(alias, module)| (alias.as_str(), module.as_str()))
    }
}

impl Combine for CommonAliases {
    fn combine_with(&mut self, mut other: Self) {
        // `self` takes precedence over `other`, and `extend` overwrites what it lands on, so the
        // lower-precedence map is the one that gets extended
        std::mem::swap(&mut self.inner, &mut other.inner);
        self.inner.extend(other.inner);
    }
}

impl FromIterator<(String, String)> for CommonAliases {
    fn from_iter<T: IntoIterator<Item = (String, String)>>(iter: T) -> Self {
        Self {
            inner: iter.into_iter().collect(),
        }
    }
}

/// Features that are still being designed, and are off unless the project asks
/// for them by name.
///
/// An experimental feature may change or be withdrawn without the deprecation
/// period a stable one gets. Opting in says you would rather have it than that
/// guarantee.
#[derive(
    Debug,
    Default,
    Clone,
    Eq,
    PartialEq,
    Hash,
    Combine,
    Serialize,
    Deserialize,
    OptionsMetadata,
    get_size2::GetSize,
)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ExperimentalOptions {
    /// Whether an `implements` declaration is enforced.
    ///
    /// `implements Backend` obliges the module that writes it to answer the
    /// protocol, and a `for` clause in a package's `__init__` imposes the same
    /// obligation on the modules its patterns name. With this off the declaration
    /// still parses and still lowers, but nothing is checked against it — and a
    /// declaration written anyway is reported, rather than quietly doing nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"false"#,
        value_type = "bool",
        example = r#"
            # hold every module in `backends` to the `Backend` protocol
            module-api = true
        "#
    )]
    module_api: Option<bool>,

    /// Whether a `build:` block declares build stamps.
    ///
    /// `build:` declares the values a build settles when it produces the artifact
    /// — the commit it was built from, the time it was built at — and each is read
    /// as `build.NAME` at the type it declares. With this off the block still
    /// parses and still lowers, so a program that reads a stamp keeps working, but
    /// writing one is reported: nothing settles a stamp the project has not asked
    /// for, so it would silently stand for its default, or for nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"false"#,
        value_type = "bool",
        example = r#"
            # let the program read the commit it was built from
            build-stamps = true
        "#
    )]
    build_stamps: Option<bool>,
}

impl ExperimentalOptions {
    fn to_settings(&self) -> ExperimentalSettings {
        ExperimentalSettings {
            module_api: self.module_api.unwrap_or_default(),
            build_stamps: self.build_stamps.unwrap_or_default(),
        }
    }
}

#[derive(
    Debug,
    Default,
    Clone,
    Eq,
    PartialEq,
    Hash,
    Serialize,
    Deserialize,
    OptionsMetadata,
    get_size2::GetSize,
)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct AnalysisOptions {
    /// This setting controls when ty infers return types for functions without an explicit
    /// return type annotation.
    ///
    /// - `"never"`: Do not infer return types. Unannotated functions will have a return type of
    ///   `Unknown`, apart from what an overload group supplies.
    /// - `"always"`: A missing return type is taken from the method the function overrides, when
    ///   that method has one, declared or inferred, and otherwise from the body: the union of what
    ///   it returns, plus `None` when control can also fall off the end. An empty body returns
    ///   `None`, a body that always raises returns `Never`, and a generator returns a generator.
    ///
    /// An explicit annotation always wins, and so does anything an overload group supplies. Lambda
    /// functions are not affected by this setting and their return type will always be inferred.
    /// `sound-types = true` implies `"always"`, unless this option is set in the same table or in
    /// one that takes precedence over it.
    ///
    /// Defaults to `"always"`, and to `"never"` under the `ty-compatible` type checking preset.
    ///
    /// Functions in stubs and `if TYPE_CHECKING` blocks are never considered for return type
    /// inference.
    #[option(
        default = r#""always""#,
        value_type = r#""never" | "always""#,
        example = r#"
            return-type-inference = "always"
        "#
    )]
    pub return_type_inference: Option<ReturnTypeInference>,

    /// Whether ty should use strict narrowing for unspecialized generic classes in
    /// `isinstance()` and `issubclass()` checks, `match` class patterns, and `TypeIs` checks.
    ///
    /// When enabled, ty narrows to the top materialization of the class. For example,
    /// `isinstance(value, list)` narrows a value of type `object` to `list[*]` (the top
    /// materialization `Top[list[Unknown]]`), representing the (infinite) union of all possible
    /// `list` specializations. Iterating
    /// over the list would yield values of type `object`.
    ///
    /// When disabled, ty uses gradual generic narrowing, preserving compatible type
    /// arguments from the original type where possible. For example,
    /// `isinstance(value, list)` narrows a value of type `Sequence[int]` to `list[int]`.
    /// If no specialization is available, the same check narrows a value of type `object`
    /// to `list[Unknown]`; items of any type can then be appended to the list. Class
    /// patterns such as `case list():` follow the same behavior.
    ///
    /// Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.
    #[option(
        default = r#"true"#,
        value_type = "bool",
        example = r#"
            # Narrow an unspecialized generic class to its `Unknown` specialization
            strict-generic-narrowing = false
        "#
    )]
    pub strict_generic_narrowing: Option<bool>,

    /// Which unstable places a test or an assignment narrows.
    ///
    /// A test narrows the place it reads for the code it guards, and an assignment narrows the
    /// place it binds for the code after it. Either is sound only while the place still holds the
    /// value it was narrowed to. A local variable keeps it, and so does a name declared `Final` or
    /// `let`. An attribute or a subscript may be changed by any call between the narrowing and the
    /// read, as may a local that a nested function rebinds through `nonlocal`, and a module-level
    /// name may be rebound by any function through `global`. A nested function's free variable
    /// keeps its value when the enclosing function doesn't bind it again after defining the nested
    /// function, nor in a loop; otherwise the enclosing function may rebind it while the nested one
    /// runs, as a generator or a coroutine that resumes, or on another thread. A list, set or dict
    /// comprehension and a class body run where they are written, so they read the enclosing
    /// function's locals as the function does.
    ///
    /// An attribute may change between a test and the read, and between an assignment and the
    /// read:
    ///
    /// ```python
    /// def f(a: A) -> int:
    ///     if a.x is not None:
    ///         reset(a)  # may set `a.x` back to `None`
    ///         return a.x
    ///     return 0
    ///
    /// def g(a: A) -> int | None:
    ///     a.x = 1
    ///     reset(a)
    ///     return a.x  # not `1`: `reset` may have set it back to `None`
    /// ```
    ///
    /// - `"all"`: every place narrows, stable or not.
    /// - `"module-names"`: of the unstable places, only module-level names narrow.
    /// - `"none"`: only stable places narrow. Copy an attribute into a local to narrow it:
    ///   `x = a.x`, or `let x = a.x` in a `.by` file.
    ///
    /// An attribute that doesn't narrow reads the type its class declares, or, where the class
    /// declares none, the type inferred from every assignment to it. A subscript that doesn't
    /// narrow reads what `__getitem__` returns. A name that doesn't narrow reads the type it has
    /// across all of its bindings, as another module sees it: the type it is declared with, or
    /// else every binding of it combined. Under `"none"`, that holds for a module-level name read
    /// at module level too:
    ///
    /// ```python
    /// x = None
    /// x = f()
    /// x.attr  # `x` is `None` or what `f` returns, here as in any function that reads it
    /// ```
    ///
    /// Defaults to `"all"`.
    #[option(
        default = r#""all""#,
        value_type = r#""all" | "module-names" | "none""#,
        example = r#"
            # Narrow locals, `let` names and module-level names, but not attributes,
            # subscripts or locals a nested function rebinds through `nonlocal`
            narrow-unstable = "module-names"
        "#
    )]
    pub narrow_unstable: Option<NarrowUnstable>,

    /// Configure ty's behavior regarding type inference and narrowing of equality
    /// checks.
    ///
    /// Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.
    ///
    /// With this option disabled, ty makes various assumptions about equality checks that
    /// match the intuitions of most Python programmers, but may not be fully sound in all
    /// situations. Leaving it enabled makes ty conservative about those assumptions, making it
    /// less likely to infer `Literal[True]` or `Literal[False]` as the result of an
    /// equality check. This has various effects on type checking, including fewer type
    /// narrowing opportunities and more conservative assumptions regarding control flow.
    ///
    /// One such unsound assumption is narrowing an object `x` of type `str` to `Literal["a"]`
    /// after an `if x == "a"` check. This is unsound because a subclass of `str` with value
    /// `"a"` will (by default) compare equal to `"a"`, but will not be of type `Literal["a"]`:
    ///
    /// ```pycon
    /// >>> # `Literal["a"]` can only be inhabited by instances of exactly `str`, not
    /// >>> # subclasses, but str subclasses compare equal by default:
    /// >>> class StringSubclass(str): ...
    /// ...
    /// >>> StringSubclass("a") == "a"
    /// True
    /// >>>
    /// >>> # This also applies to `StrEnum`s:
    /// >>> from enum import StrEnum
    /// >>> class MyEnum(StrEnum):
    /// ...     A = "a"
    /// ...
    /// >>> MyEnum.A == "a"
    /// True
    /// ```
    ///
    /// This option prevents the unsound narrowing of `x` to `Literal["a"]`, and instead keeps
    /// it as `str`:
    ///
    /// ```python
    /// from typing import Literal
    ///
    /// def parse(value: str) -> Literal["a"] | None:
    ///     # with `strict-equality-semantics` enabled, no narrowing will occur here,
    ///     # and an error will be emitted on the `return` statement.
    ///     if value == "a":
    ///         return value
    ///     return None
    /// ```
    ///
    /// Another assumption ty makes by default is that subclasses will never override `__eq__` or
    /// `__ne__`. This allows ty to narrow the following union based on an equality check, despite
    /// the fact that an instance of a subclass of `Foo` could compare equal to `None`, and it's
    /// perfectly valid to pass an instance of a subclass into the `x` parameter of this function:
    ///
    /// ```python
    /// def narrow(x: Foo | None, other: Foo) -> None:
    ///     if x == other:
    ///         # with this option enabled, `x` still has type `Foo | None` here,
    ///         # since it is legal to subclass `Foo` and override its `__eq__` method.
    ///         reveal_type(x)
    /// ```
    ///
    /// Many operations in Python implicitly call `__eq__` under the hood, and this option
    /// impacts those too. For example, it also impacts narrowing from `in` checks, and narrowing
    /// in `match` statements that use value patterns:
    ///
    /// ```python
    /// def narrow_in(x: Foo | None, other: list[Foo]) -> None:
    ///     if x in other:
    ///         # with this option enabled, `x` still has type `Foo | None` here,
    ///         # since the `in` operator implicitly calls `__eq__` on each element of `other`.
    ///         reveal_type(x)
    ///
    ///
    /// def narrow_match(x: str) -> None:
    ///     match x:
    ///         case "a":
    ///             # with this option enabled, `x` still has type `str` here,
    ///             # since this `case` branch will be taken by any object that compares
    ///             # equal to `"a"`, including subclasses of `str`.
    ///             reveal_type(x)
    /// ```
    #[option(
        default = r#"false"#,
        value_type = "bool",
        example = r#"
        # Preserve broad builtin types instead of narrowing them to literals
        strict-equality-semantics = true
        "#
    )]
    #[serde(alias = "strict-literal-narrowing")]
    pub strict_equality_semantics: Option<bool>,

    /// Whether ty should respect `type: ignore` comments.
    ///
    /// When set to `false`, `type: ignore` comments are treated like any other normal
    /// comment and can't be used to suppress ty errors (you have to use `ty: ignore` instead).
    ///
    /// Setting this option can be useful when using ty alongside other type checkers or when
    /// you prefer using `ty: ignore` over `type: ignore`.
    ///
    /// Defaults to `true`.
    #[option(
        default = r#"true"#,
        value_type = "bool",
        example = r#"
        # Disable support for `type: ignore` comments
        respect-type-ignore-comments = false
        "#
    )]
    pub respect_type_ignore_comments: Option<bool>,

    /// Whether to disable "fluid specializations", a basedpython feature that widens the
    /// inferred generic specialization of an unannotated binding flow-sensitively based on
    /// its later uses in the same scope.
    ///
    /// When set to `true`, each unannotated binding keeps the specialization it was inferred
    /// with at its creation site; later uses no longer widen or lock it.
    ///
    /// Defaults to `false`, and to `true` under the `ty-compatible` type checking preset.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"false"#,
        value_type = "bool",
        example = r#"
        # Turn off fluid specializations
        disable-fluid-specializations = true
        "#
    )]
    pub disable_fluid_specializations: Option<bool>,

    /// Whether a `let` or `var` declaration written inside a block binds its name for
    /// that block only. This is a basedpython feature.
    ///
    /// Python has no block scopes: a name bound anywhere in a function is a local of
    /// that whole function, and the python a `.by` file lowers to keeps it that way. So
    /// this is a rule the checker enforces rather than something the emitted code does:
    ///
    /// ```by
    /// if flag:
    ///     let a = 1
    ///
    /// print(a)  # error: `a` is not in scope here
    /// ```
    ///
    /// Only the binding keyword scopes a name to its block. A plain `a = 1` binds for
    /// the whole enclosing function or module, as it does in python.
    ///
    /// Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"true"#,
        value_type = "bool",
        example = r#"
        # Let a `let` or `var` in a block be visible for the rest of the scope
        block-scoped-declarations = false
        "#
    )]
    pub block_scoped_declarations: Option<bool>,

    /// Whether `float` and `complex` annotations mean *only* themselves. This is a
    /// basedpython feature.
    ///
    /// The typing spec's special case says an `int` is acceptable wherever a `float` is
    /// asked for, so `x: float` really declares `int | float`. A `.by` file opts out of
    /// that already; this makes the same model available to a `.py` one, per module.
    ///
    /// It is not only a checking question. The wider annotation is why a `.py`
    /// `list[float]` cannot be laid out as an unboxed buffer and a `.py` class cannot
    /// have `double` fields, so `by compile` reads this to choose a representation.
    ///
    /// Defaults to `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"false"#,
        value_type = "bool",
        example = r#"
        # `float` means float, so a numeric module compiles to unboxed doubles
        strict-float = true
        "#
    )]
    pub strict_float: Option<bool>,

    /// Whether to infer sound (non-gradual) types wherever a precise type is available. This is a
    /// basedpython feature.
    ///
    /// Python's gradual guarantee requires a type checker to fall back to a gradual type whenever
    /// an annotation is missing, even when a precise type could be inferred. In a fully typed
    /// project that is pure boilerplate: it forces an annotation to be written for something the
    /// checker already knows. When set to `true`, this option deliberately breaks the gradual
    /// guarantee and uses the precise type instead. It affects:
    ///
    /// - **Unannotated parameters**: each one opens an anonymous type parameter named after it,
    ///   bounded by everything the function requires of it — the promoted type of its default, the
    ///   members its body reads and calls, the parameters it is forwarded into, and any `assert` at
    ///   the top of the body. So `def f(a=1)` rejects a `str` at a call site, and
    ///   `def ident(x): return x` is inferred as the identity function. A lambda parameter with a
    ///   default takes that default's promoted type directly.
    /// - **Unannotated return types**: the union of what the body returns, plus `None` when control
    ///   can fall off the end. An empty body returns `None` and a body that always raises returns
    ///   `Never`; a generator returns a generator.
    /// - **Unannotated methods that override a base method**: the parameter and return types are
    ///   inherited from the overridden method, including from `Protocol` members and
    ///   `abstractmethod` declarations.
    /// - **Bare `ClassVar` annotations**: `x: ClassVar = 1` declares `int` rather than the union of
    ///   `Unknown` and the inferred type.
    /// - **Empty collection literals**: `[]` has element type `Never`, so passing one to a generic
    ///   call solves from it precisely instead of leaking `Unknown`.
    ///
    /// An explicit annotation always takes priority over any of the above.
    ///
    /// The first three are the options `infer-unannotated-signatures` and `return-type-inference`. A
    /// table that turns this on turns them on too, unless it sets them itself or a table that takes
    /// precedence over it does. `sound-types = false` does not turn them off.
    ///
    /// Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"true"#,
        value_type = "bool",
        example = r#"
        # Fall back to a gradual type wherever an annotation is missing
        sound-types = false
        "#
    )]
    pub sound_types: Option<bool>,

    /// Whether only a type written as `Any` is gradual in a python file. This is a basedpython
    /// feature, and always on in a `.by` file.
    ///
    /// The typing spec reads several other forms as gradual, so a checker accepts anything for
    /// them. With this on, each says what it spells:
    ///
    /// - **`Callable[..., R]`** is the type of every callable returning `R`. Nothing is known about
    ///   its parameters, so it can't be called. `Callable[Any, R]` is the gradual form.
    /// - **`*args: Any, **kwargs: Any`** takes any arguments, each unchecked, so a function that
    ///   takes fewer can't stand in for it. `*args: *Any, **kwargs: Unpack[Any]` is the gradual
    ///   form.
    /// - **`basedpython_extensions.Repeating[T]`** is any number of `T`, as an element of a tuple type or
    ///   a type argument. `*Any` is a run of unknown length, and `tuple[int, ...]` is an error.
    /// - **A generic without its arguments**, as in `x: list`, is the type of every
    ///   specialization of it. `list[Any]` is the gradual form.
    ///
    /// The setting of the module that declares a type decides how the type is read, wherever it
    /// is used.
    ///
    /// Defaults to `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"false"#,
        value_type = "bool",
        example = r#"
        # Only `Any` is gradual
        explicit-gradual = true
        "#
    )]
    pub explicit_gradual: Option<bool>,

    /// Whether a function's unannotated parameters are given the types its body determines. This is
    /// a basedpython feature.
    ///
    /// Python's gradual guarantee makes an unannotated parameter say nothing: it accepts anything.
    /// That is the largest remaining source of `Unknown` in an otherwise typed project, and it
    /// silently swallows real mistakes. With this enabled, each unannotated parameter opens an
    /// anonymous type parameter named after it — the same hole `some` spells by hand — bounded by
    /// everything the function requires of it: the promoted type of its default, the members its
    /// body reads and calls, the parameters it is forwarded into, and any `assert` at the top of the
    /// body. Naming the hole is what keeps what a call passes in connected to what it gets back, so
    /// `def ident(x): return x` is inferred as the identity function.
    ///
    /// A missing return type is recovered separately, by `return-type-inference`.
    /// `sound-types = true` implies `true`, unless this option is set in the same table or in one
    /// that takes precedence over it.
    ///
    /// Nothing is invented from a use this analysis cannot read, so such a parameter stays gradual
    /// and its body keeps type-checking exactly as it did. An explicit annotation always wins, and
    /// so does anything an overload group or an overridden base method already supplies.
    ///
    /// Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"true"#,
        value_type = "bool",
        example = r#"
        # Leave an unannotated function gradual
        infer-unannotated-signatures = false
        "#
    )]
    pub infer_unannotated_signatures: Option<bool>,

    /// Whether a private attribute leaves an inferred type parameter bivariant. This is a
    /// basedpython feature.
    ///
    /// A private (single-underscore or name-mangled) member is invisible to external observers, so
    /// it cannot be used to distinguish two specializations of its class, and therefore cannot
    /// constrain the class's variance:
    ///
    /// ```python
    /// class A[T]:
    ///     _t: T
    /// ```
    ///
    /// With this option enabled, `T` is inferred bivariant: nothing on `A`'s public surface
    /// mentions `T`, so `A[int]` and `A[object]` are mutually assignable. As soon as a public
    /// member mentions `T`, that member drives the inference as usual.
    ///
    /// When set to `false`, a private attribute is instead treated as immutable-but-readable,
    /// which constrains the type parameter to covariance.
    ///
    /// Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"true"#,
        value_type = "bool",
        example = r#"
        # Let private attributes constrain inferred variance to covariance
        bivariant-private-attributes = false
        "#
    )]
    pub bivariant_private_attributes: Option<bool>,

    /// Whether a type parameter that nothing in its generic mentions is inferred bivariant. This
    /// is a basedpython feature.
    ///
    /// ```python
    /// class A[T]:
    ///     x: int
    /// ```
    ///
    /// No member of `A` mentions `T`, so nothing can tell `A[int]` and `A[str]` apart, and each is
    /// assignable to the other.
    ///
    /// When set to `false`, such a type parameter is inferred covariant, as the typing spec's
    /// variance inference reports it.
    ///
    /// Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"true"#,
        value_type = "bool",
        example = r#"
        # Infer a type parameter nothing mentions as covariant
        bivariant-unused-type-parameters = false
        "#
    )]
    pub bivariant_unused_type_parameters: Option<bool>,

    /// Whether a type variable that a call leaves unsolved is solved to `Never`. This is a
    /// basedpython feature.
    ///
    /// A call can leave a type variable entirely unsolved, because no argument mentions it:
    ///
    /// ```python
    /// def f[T]() -> T: ...
    ///
    /// a = f()
    /// ```
    ///
    /// `Never` is the precise answer here: no value ever reaches that position, so nothing the
    /// call returns can be observed at type `T`. When set to `false`, the type variable falls back
    /// to the gradual `Unknown` instead, which silences any error that would follow from the call
    /// site.
    ///
    /// This applies where the type variable is an output. Where it is instead written through or
    /// passed back in — the element of an invariant `list[T]`, the parameter of a returned
    /// `Callable[[T], R]` — `Never` would say that nothing can ever be put there, so an invariant
    /// or contravariant occurrence keeps the gradual `Unknown`.
    ///
    /// A PEP 696 default (`def f[T = str]()`) always takes priority, and a `ParamSpec`,
    /// `TypeVarTuple` or keyword-variadic pack is unaffected because `Never` is not a valid
    /// solution for one.
    ///
    /// Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"true"#,
        value_type = "bool",
        example = r#"
        # Solve an unsolved type variable to `Unknown` rather than `Never`
        precise-unsolved-typevars = false
        "#
    )]
    pub precise_unsolved_typevars: Option<bool>,

    /// Whether an operator dunder of a `.py` class is checked against what python hands it. This
    /// is a basedpython feature.
    ///
    /// Python calls `__add__`, `__eq__` and the other operator dunders with whatever the other
    /// operand is, and an operand outside the domain of the parameter's annotation is read as
    /// handed back with `NotImplemented`, so that python moves on to the other operand:
    ///
    /// ```python
    /// class Money:
    ///     def __add__(self, other: "Money") -> "Money":
    ///         if not isinstance(other, Money):
    ///             return NotImplemented
    ///         return Money()
    /// ```
    ///
    /// With this enabled, `other` is also typed as whatever falls outside `Money` until the body
    /// tests it, a body that returns a value or raises for an operand it never tested is
    /// reported as [`unguarded-operand`](rules.md#unguarded-operand), and a `return
    /// NotImplemented` reached with an operand inside the domain means the operation can move on
    /// with that operand too. An operand of a class that may share a subclass with `Money` may be
    /// inside the domain, so the operation may be this method's answer as well as the other
    /// operand's.
    ///
    /// When set to `false`, the body sees the annotation, as if python only ever passed it what
    /// it says, and dispatch takes every `.py` dunder at its word that it hands back an operand
    /// that isn't assignable to the domain. A `.by` dunder is lowered with the test, and is
    /// unaffected.
    ///
    /// Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"true"#,
        value_type = "bool",
        example = r#"
        # Read a `.py` operator dunder's operand as its annotation
        checked-operator-operands = false
        "#
    )]
    pub checked_operator_operands: Option<bool>,

    /// Whether a float literal in a `.py` file is inferred as a literal type of its own. This is a
    /// basedpython feature.
    ///
    /// ```python
    /// reveal_type(1.5)  # 1.5
    /// reveal_type(1 / 2)  # 0.5
    /// reveal_type(-1.5)  # -1.5
    /// reveal_type(float("inf"))  # inf
    /// ```
    ///
    /// Arithmetic over literals folds to the float python computes, and an operation that raises
    /// at runtime, such as `1.0 / 0` or `10.0 ** 400`, is not folded. Where an inferred type is
    /// widened, as a class attribute or a list element is, a float literal widens as far as
    /// `float` does in the module doing the widening, wherever the literal was written: to
    /// `int | float` under the typing spec's numeric special case.
    /// A float literal type still cannot be written in a `.py` annotation, since `Literal[1.5]`
    /// is not a literal type python's typing accepts.
    ///
    /// When set to `false`, a float literal in a `.py` file is inferred as `float`. A `.by` file
    /// infers float literals either way.
    ///
    /// Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"true"#,
        value_type = "bool",
        example = r#"
        # Infer a `.py` float literal as `float`
        float-literal-types = false
        "#
    )]
    pub float_literal_types: Option<bool>,

    /// Whether an operation on literal operands that raises at runtime is inferred as `Never`.
    /// This is a basedpython feature.
    ///
    /// ```python
    /// reveal_type(1 / 0)  # Never
    /// reveal_type(1 << -1)  # Never
    /// reveal_type(10.0 ** 400)  # Never
    /// ```
    ///
    /// Only operands with literal types count: `x / 0` with `x: int` may reach a subclass's
    /// `__truediv__`, so it keeps its ordinary type. A float operation needs float literal types,
    /// which a `.py` file has under `float-literal-types`. An operation that returns a value with
    /// no literal type, such as a nan, still widens.
    ///
    /// When set to `false`, an operation that raises falls back to the type it would produce were
    /// it to return, such as `float` for `1 / 0`. A `.by` file infers `Never` either way.
    ///
    /// Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"true"#,
        value_type = "bool",
        example = r#"
        # Infer `1 / 0` as `float`
        precise-raising-literal-operations = false
        "#
    )]
    pub precise_raising_literal_operations: Option<bool>,

    /// Whether a functional typing definition in a class body is expected to be named by the
    /// classes it stands in. This is a basedpython feature.
    ///
    /// pickle finds a class attribute by its path from the module, so that is the name the
    /// factory is expected to be passed:
    ///
    /// ```python
    /// class Config:
    ///     UserId = NewType("Config.UserId", int)
    ///     T = TypeVar("Config.T")
    ///
    ///     class Inner:
    ///         MISSING = sentinel("Config.Inner.MISSING")
    /// ```
    ///
    /// The path runs back to the nearest function or the module: pickle finds nothing among a
    /// function's locals, so a definition in a function is expected to be named by its own name,
    /// and one in a class the function defines by that class's path. A name the class body
    /// declares `global` or `nonlocal` binds elsewhere and is expected unqualified, and so is an
    /// enum given a `qualname`. It applies to
    /// [`mismatched-newtype-name`](rules.md#mismatched-newtype-name),
    /// [`mismatched-typevar-name`](rules.md#mismatched-typevar-name),
    /// [`mismatched-paramspec-name`](rules.md#mismatched-paramspec-name),
    /// [`mismatched-typevartuple-name`](rules.md#mismatched-typevartuple-name),
    /// [`mismatched-type-alias-name`](rules.md#mismatched-type-alias-name),
    /// [`mismatched-typeddict-name`](rules.md#mismatched-typeddict-name),
    /// [`mismatched-enum-name`](rules.md#mismatched-enum-name) and
    /// [`mismatched-sentinel-name`](rules.md#mismatched-sentinel-name).
    ///
    /// When set to `false`, the definition is expected to be named by the variable alone, and a
    /// sentinel by the variable alone or qualified by its classes. A `.by` file expects the
    /// qualified name either way, as that is the name its lowering writes.
    ///
    /// Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"true"#,
        value_type = "bool",
        example = r#"
        # Expect `N = NewType("N", int)` in a class body
        qualified-class-attribute-names = false
        "#
    )]
    pub qualified_class_attribute_names: Option<bool>,

    /// Whether a type variable that only appears in a function's returned callable stays bound to
    /// the function, as it is written.
    ///
    /// ```python
    /// def counter[T]() -> Callable[[T], T]:
    ///     state: list[T] = []
    ///
    ///     def remember(t: T) -> T:
    ///         if state:
    ///             return state[0]
    ///         state.append(t)
    ///         return t
    ///
    ///     return remember
    /// ```
    ///
    /// `T` belongs to `counter`: one call of `counter` makes one `remember`, and every call of that
    /// `remember` shares the one `state`. By default, `T` is instead moved onto the returned
    /// callable, which then reads as the generic `[T](T) -> T` — mypy's reading. That is unsound
    /// here: it accepts `remember(1)` followed by `remember("a") + "b"`, where the second call
    /// returns the `int` the first one stored.
    ///
    /// When set to `true`, `T` stays on `counter` as it is written. A call that solves `T`, such as
    /// one assigned to a `Callable[[int], int]`, then reports the second call. A call that leaves
    /// `T` unsolved returns the gradual `(Unknown) -> Unknown`, which reports nothing. This applies
    /// to `.py` and `.by` files alike.
    ///
    /// Third-party decorator factories are commonly written for mypy's reading:
    /// `def route(rule: str) -> Callable[[F], F]` relies on `F` moving onto the returned callable.
    /// With this enabled, a function decorated with such a factory declared in a module this
    /// applies to has type `Unknown`.
    ///
    /// Defaults to `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"false"#,
        value_type = "bool",
        example = r#"
        # Keep a type variable that only a returned callable mentions on the function
        lexical-return-callable-typevars = true
        "#
    )]
    pub lexical_return_callable_typevars: Option<bool>,

    /// Whether [`lexical-return-callable-typevars`](#lexical-return-callable-typevars) also applies
    /// to the standard library's stubs.
    ///
    /// typeshed is written for the reading that moves the type variable onto the returned
    /// callable. `unittest.skip(reason)` is declared to return a `Callable[[F], F]` that relies on
    /// it, so under the lexical reading a function decorated with `@unittest.skip("...")` would
    /// lose its type. A stub resolved from the standard library search path — the bundled
    /// typeshed or a custom one set with `environment.typeshed` — therefore keeps that reading
    /// unless this is set to `true` as well as `lexical-return-callable-typevars`. On its own it
    /// has no effect.
    ///
    /// The bundled typeshed matches no `overrides` pattern, so for it this is read from the
    /// project-wide `analysis` table.
    ///
    /// Defaults to `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"false"#,
        value_type = "bool",
        example = r#"
        # Read typeshed's returned callables lexically too
        lexical-return-callable-typevars-in-typeshed = true
        "#
    )]
    pub lexical_return_callable_typevars_in_typeshed: Option<bool>,

    /// Whether the exceptions raised in the project's python files are tracked, as they are in
    /// basedpython files. This is a basedpython feature. A dependency's python is not tracked:
    /// a call into it raises nothing, as a call into a stub does.
    ///
    /// Python has no `raises` clause, so a python function's exception set is what its body
    /// raises. Tracking it means a basedpython caller sees what a call into python code can raise,
    /// and a `with` statement in a python file knows which exceptions its context manager can
    /// swallow — so the code after it is reachable only when the manager may swallow what its
    /// body raised:
    ///
    /// ```python
    /// from contextlib import contextmanager
    ///
    /// @contextmanager
    /// def ignore_type_errors():
    ///     try:
    ///         yield
    ///     except TypeError:
    ///         pass
    ///
    /// def f():
    ///     with ignore_type_errors():
    ///         raise TypeError
    ///     print("reached")  # reachable, since the manager swallows the `TypeError`
    /// ```
    ///
    /// Defaults to `true`, and to `false` under the `ty-compatible` type checking preset, where a
    /// context manager suppresses exceptions only when its exit method returns `bool`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"true"#,
        value_type = "bool",
        example = r#"
        # Track exceptions in basedpython files only
        python-exception-tracking = false
        "#
    )]
    pub python_exception_tracking: Option<bool>,

    /// Whether a context manager swallows an exception wherever its exit method's return type may
    /// be truthy. This is a basedpython feature.
    ///
    /// Python swallows the exception in flight when `__exit__` returns something truthy, so a
    /// return type that is always truthy always swallows, one that is always falsy never does, and
    /// any other may. `Any` is taken to swallow nothing:
    ///
    /// ```python
    /// class Ignore:
    ///     def __enter__(self) -> None: ...
    ///     def __exit__(self, *args: object) -> bool | None:
    ///         return True
    ///
    /// def f():
    ///     with Ignore():
    ///         raise ValueError
    ///     return 1  # reachable, since the manager may swallow the `ValueError`
    /// ```
    ///
    /// When set to `false`, the typing specification's rule applies: only an exit method returning
    /// exactly `bool` or `Literal[True]` can swallow, and `bool | None` is taken to swallow nothing.
    ///
    /// The setting covers the exit methods declared in the project's own files. One declared in a
    /// dependency follows what the dependency was built with, which its `by.typed` records, and the
    /// typing specification's rule when it has no such record. The standard library follows the
    /// typing specification's rule.
    ///
    /// Defaults to `true`, and to `false` under the `ty-compatible` type checking preset.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"true"#,
        value_type = "bool",
        example = r#"
        # Take `-> bool | None` to swallow nothing
        truthy-exit-suppression = false
        "#
    )]
    pub truthy_exit_suppression: Option<bool>,

    /// A list of classes whose values do not count as a distinct member of an
    /// [`overlapping-condition`](rules.md#overlapping-condition).
    ///
    /// `if not x` over a `str | Literal[False]` selects both an empty `str` and `False`, and is
    /// reported because the branch cannot tell them apart. Listing `str` here says that conflating
    /// an empty `str` with anything else is fine, so only `False` is left and the condition is
    /// accepted.
    ///
    /// Entries are qualified class names (`decimal.Decimal`). A class in `builtins` may also be
    /// spelled bare (`int`).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"[]"#,
        value_type = "list[str]",
        example = r#"
            # Accept a falsy `int` or `str` sharing a branch with another member
            overlapping-condition-exempt-types = ["int", "str"]
        "#
    )]
    pub overlapping_condition_exempt_types: Option<Vec<RangedValue<String>>>,

    /// A list of classes never reported as an
    /// [`implicit-object-repr`](rules.md#implicit-object-repr).
    ///
    /// A class deriving from one of these is exempt too, so listing a base opts out a whole
    /// hierarchy.
    ///
    /// Entries are qualified class names (`decimal.Decimal`). A class in `builtins` may also be
    /// spelled bare (`int`).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"[]"#,
        value_type = "list[str]",
        example = r#"
            # Never report a bare `Thread` or `Lock`
            implicit-object-repr-exempt-types = ["threading.Thread", "threading.Lock"]
        "#
    )]
    pub implicit_object_repr_exempt_types: Option<Vec<RangedValue<String>>>,

    /// A list of classes whose stub is taken at its word when looking for an
    /// [`implicit-object-repr`](rules.md#implicit-object-repr).
    ///
    /// A stub normally settles nothing, because it omits `__str__` and `__repr__` whether or not
    /// the runtime class has them — `int` declares neither and still prints as a number. For a
    /// class listed here the omission counts as real, the same way it would for a class written
    /// in source, so a value of that class is reported unless the stub does declare one.
    ///
    /// Defaults to the two whose bare repr is seen most often: `types.FunctionType`, which prints
    /// `<function f at 0x...>`, and `builtins.type`, which prints `<class 'C'>`.
    ///
    /// Entries are qualified class names (`decimal.Decimal`). A class in `builtins` may also be
    /// spelled bare (`int`).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"["types.FunctionType", "builtins.type"]"#,
        value_type = "list[str]",
        example = r#"
            # Also report a bare module object
            implicit-object-repr-report-types = ["types.FunctionType", "type", "types.ModuleType"]
        "#
    )]
    pub implicit_object_repr_report_types: Option<Vec<RangedValue<String>>>,

    /// A list of declarations whose result may be thrown away without an
    /// [`unused-return-value`](rules.md#unused-return-value) report, as if each were decorated
    /// with `@ignorable_return_value`.
    ///
    /// This is for declarations that can't be decorated, such as those of a third-party package.
    /// An entry is a dotted name, written the way it is imported: a function or method
    /// (`requests.post`, `requests.Session.get`), a class, standing for its constructor and the
    /// methods its body defines, or a module or package, standing for everything declared in it.
    /// A name a package re-exports is found where the package exports it, so `requests.post`
    /// names the function `requests.api` defines. An entry that names nothing is reported as an
    /// `unresolved-declaration-name` warning.
    ///
    /// The most specific marking of a declaration decides: one of the function itself, then of
    /// the class that defines it, then of its module, innermost package first. A decorator and an
    /// entry naming the same declaration, or the same class or module, are read together, and
    /// `must-use-return-value` wins over this list there, as `@must_use_return_value` does over
    /// `@ignorable_return_value` on one declaration.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"[]"#,
        value_type = "list[str]",
        example = r#"
            # Calling `requests.post` for its side effect is expected
            ignorable-return-value = ["requests.post"]
        "#
    )]
    pub ignorable_return_value: Option<Vec<RangedValue<String>>>,

    /// A list of declarations whose result must be used, as if each were decorated with
    /// `@must_use_return_value`: a call that throws it away is reported as an
    /// [`unused-return-value`](rules.md#unused-return-value) even when the declaration's class
    /// or module is marked ignorable, or when it hands back what it was given.
    ///
    /// Entries are named as for [`ignorable-return-value`](#ignorable-return-value).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"[]"#,
        value_type = "list[str]",
        example = r#"
            # Everything `fluent` declares may be discarded, except what `build` returns
            ignorable-return-value = ["fluent"]
            must-use-return-value = ["fluent.Builder.build"]
        "#
    )]
    pub must_use_return_value: Option<Vec<RangedValue<String>>>,

    /// Whether an instance with no `__bool__` and no `__len__` counts as always truthy when
    /// looking for an [`overlapping-condition`](rules.md#overlapping-condition).
    ///
    /// Such an instance is only *ambiguously* truthy — a subclass may define `__bool__` — so by
    /// default it is a falsy member of `if not x` just as `False` is. Enabling this assumes the
    /// class means what it looks like it means, which drops the reports for `if not x` over an
    /// instance or a `False` sentinel. (`truthiness-test-of-none-union`, which reports a `None`
    /// sentinel, always makes this assumption.)
    ///
    /// Defaults to `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"false"#,
        value_type = "bool",
        example = r#"
            # `if not x` over a `Foo | None` only selects `None`
            overlapping-condition-assume-truthy-instances = true
        "#
    )]
    pub overlapping_condition_assume_truthy_instances: Option<bool>,

    /// A list of module glob patterns for which `import-not-found` and
    /// `missing-module-member` diagnostics should be suppressed.
    /// For `from pkg import name`, ty matches against `pkg` if the module cannot be resolved,
    /// and against `pkg.name` if the module resolves but the name cannot be imported.
    ///
    /// Details on supported glob patterns:
    /// - `*` matches zero or more characters except `.`. For example, `foo.*` matches `foo.bar` but
    ///   not `foo.bar.baz`; `foo*` matches `foo` and `foobar` but not `foo.bar` or `barfoo`; and `*foo`
    ///   matches `foo` and `barfoo` but not `foo.bar` or `foobar`.
    /// - `**` matches any number of module components (e.g., `foo.**` matches `foo`, `foo.bar`, etc.)
    /// - Prefix a pattern with `!` to exclude matching modules
    ///
    /// When multiple patterns match, later entries take precedence.
    ///
    /// Glob patterns can be used in combinations with each other. For example, to suppress errors for
    /// any module where the first component contains the substring `test`, use `*test*.**`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"[]"#,
        value_type = "list[str]",
        example = r#"
            # Suppress errors for all `test` modules except `test.foo`
            allowed-unresolved-imports = ["test.**", "!test.foo"]
        "#
    )]
    pub allowed_unresolved_imports: Option<Vec<RangedValue<String>>>,

    /// A list of module glob patterns whose imports should be replaced with `typing.Any`.
    ///
    /// Unlike `allowed-unresolved-imports`, this setting replaces the module's type information
    /// with `typing.Any` even if the module can be resolved. Import diagnostics are
    /// unconditionally suppressed for matching modules.
    ///
    /// - Prefix a pattern with `!` to exclude matching modules
    ///
    /// When multiple patterns match, later entries take precedence.
    ///
    /// Glob patterns can be used in combinations with each other. For example, to suppress errors for
    /// any module where the first component contains the substring `test`, use `*test*.**`.
    ///
    /// When multiple patterns match, later entries take precedence.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"[]"#,
        value_type = "list[str]",
        example = r#"
            # Replace all pandas and numpy imports with Any
            replace-imports-with-any = ["pandas.**", "numpy.**"]
        "#
    )]
    pub replace_imports_with_any: Option<Vec<RangedValue<String>>>,

    /// The requirement groups the matching files may import from.
    ///
    /// `project` names `[project].dependencies`, an extra or a PEP 735 dependency group
    /// is named by its own name, and `*` names every group.
    ///
    /// When this is unset, a file may import from every group unless it is part of what
    /// the project ships — the modules named by `shipped-modules` — in which case it may
    /// import only `project` and the extras. Nothing the project ships can import a
    /// dependency group, because nothing installs one alongside the project.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"null"#,
        value_type = "list[str]",
        example = r#"
            [[tool.ty.overrides]]
            include = ["tests/**"]

            [tool.ty.overrides.analysis]
            dependency-groups = ["project", "dev", "test"]
        "#
    )]
    pub dependency_groups: Option<Vec<RangedValue<String>>>,

    /// The top-level modules the project ships.
    ///
    /// Defaults to the module named after `[project].name`: a project named `my-lib`
    /// ships `my_lib`. Only a project that ships several unrelated modules, or one whose
    /// module is not named after it, needs to say.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"null"#,
        value_type = "list[str]",
        example = r#"
            shipped-modules = ["foo", "foo_plugins"]
        "#
    )]
    pub shipped_modules: Option<Vec<RangedValue<String>>>,

    /// The dependencies this project hands to its own users.
    ///
    /// A library whose interface is partly made of another distribution's types — one that
    /// returns numpy arrays, or takes a pydantic model — can say so, and then a project
    /// that depends on this one may import those distributions without declaring them
    /// itself.
    ///
    /// Only what the project already depends on can be exported, and the claim only
    /// travels one link: exporting a distribution does not export whatever *it* depends
    /// on, unless that distribution exports it in turn.
    ///
    /// This is written into the `by.typed` marker when the project is built, because that
    /// is what its users have — a `pyproject.toml` is not installed with the package.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"null"#,
        value_type = "list[str]",
        example = r#"
            exported-dependencies = ["numpy"]
        "#
    )]
    pub exported_dependencies: Option<Vec<RangedValue<String>>>,
}

impl Combine for AnalysisOptions {
    fn combine_with(&mut self, mut other: Self) {
        self.resolve_sound_types_implications();
        other.resolve_sound_types_implications();
        let Self {
            return_type_inference,
            strict_generic_narrowing,
            narrow_unstable,
            strict_equality_semantics,
            respect_type_ignore_comments,
            allowed_unresolved_imports,
            replace_imports_with_any,
            block_scoped_declarations,
            strict_float,
            disable_fluid_specializations,
            sound_types,
            explicit_gradual,
            infer_unannotated_signatures,
            bivariant_private_attributes,
            bivariant_unused_type_parameters,
            precise_unsolved_typevars,
            checked_operator_operands,
            float_literal_types,
            precise_raising_literal_operations,
            qualified_class_attribute_names,
            python_exception_tracking,
            truthy_exit_suppression,
            lexical_return_callable_typevars,
            lexical_return_callable_typevars_in_typeshed,
            overlapping_condition_exempt_types,
            overlapping_condition_assume_truthy_instances,
            implicit_object_repr_exempt_types,
            implicit_object_repr_report_types,
            ignorable_return_value,
            must_use_return_value,
            dependency_groups,
            shipped_modules,
            exported_dependencies,
        } = other;
        self.return_type_inference
            .combine_with(return_type_inference);
        self.strict_generic_narrowing
            .combine_with(strict_generic_narrowing);
        self.narrow_unstable.combine_with(narrow_unstable);
        self.strict_equality_semantics
            .combine_with(strict_equality_semantics);
        self.respect_type_ignore_comments
            .combine_with(respect_type_ignore_comments);
        self.allowed_unresolved_imports
            .combine_with(allowed_unresolved_imports);
        self.replace_imports_with_any
            .combine_with(replace_imports_with_any);
        self.block_scoped_declarations
            .combine_with(block_scoped_declarations);
        self.strict_float.combine_with(strict_float);
        self.disable_fluid_specializations
            .combine_with(disable_fluid_specializations);
        self.sound_types.combine_with(sound_types);
        self.explicit_gradual.combine_with(explicit_gradual);
        self.infer_unannotated_signatures
            .combine_with(infer_unannotated_signatures);
        self.bivariant_private_attributes
            .combine_with(bivariant_private_attributes);
        self.bivariant_unused_type_parameters
            .combine_with(bivariant_unused_type_parameters);
        self.precise_unsolved_typevars
            .combine_with(precise_unsolved_typevars);
        self.checked_operator_operands
            .combine_with(checked_operator_operands);
        self.float_literal_types.combine_with(float_literal_types);
        self.precise_raising_literal_operations
            .combine_with(precise_raising_literal_operations);
        self.qualified_class_attribute_names
            .combine_with(qualified_class_attribute_names);
        self.python_exception_tracking
            .combine_with(python_exception_tracking);
        self.truthy_exit_suppression
            .combine_with(truthy_exit_suppression);
        self.lexical_return_callable_typevars
            .combine_with(lexical_return_callable_typevars);
        self.lexical_return_callable_typevars_in_typeshed
            .combine_with(lexical_return_callable_typevars_in_typeshed);
        self.overlapping_condition_exempt_types
            .combine_with(overlapping_condition_exempt_types);
        self.overlapping_condition_assume_truthy_instances
            .combine_with(overlapping_condition_assume_truthy_instances);
        self.implicit_object_repr_exempt_types
            .combine_with(implicit_object_repr_exempt_types);
        self.implicit_object_repr_report_types
            .combine_with(implicit_object_repr_report_types);
        self.ignorable_return_value
            .combine_with(ignorable_return_value);
        self.must_use_return_value
            .combine_with(must_use_return_value);
        self.dependency_groups.combine_with(dependency_groups);
        self.shipped_modules.combine_with(shipped_modules);
        self.exported_dependencies
            .combine_with(exported_dependencies);
    }
}

impl AnalysisOptions {
    /// writes into this table what its own `sound-types = true` implies, see
    /// [`SoundTypesImplications`]
    fn resolve_sound_types_implications(&mut self) {
        let SoundTypesImplications {
            return_type_inference,
            infer_unannotated_signatures,
        } = SoundTypesImplications::resolve(
            self.sound_types,
            self.return_type_inference,
            self.infer_unannotated_signatures,
        );
        self.return_type_inference = return_type_inference;
        self.infer_unannotated_signatures = infer_unannotated_signatures;
    }

    fn lint_override(&self, db: &dyn Db, diagnostics: &mut Vec<OptionDiagnostic>) {
        let mut lint_patterns = |patterns: &[RangedValue<String>], name| {
            let mut builder = ModuleGlobSetBuilder::new();
            for pattern in patterns {
                if let Err(error) = builder.add(pattern) {
                    diagnostics.push(OptionDiagnostic::invalid_module_glob(
                        db,
                        pattern,
                        name,
                        error,
                        Severity::Warning,
                    ));
                }
            }
        };
        if let Some(patterns) = &self.allowed_unresolved_imports {
            lint_patterns(patterns, "allowed_unresolved_imports");
        }
        if let Some(patterns) = &self.replace_imports_with_any {
            lint_patterns(patterns, "replace_imports_with_any");
        }
    }

    pub(crate) fn to_settings(
        &self,
        db: &dyn Db,
        defaults: SettingsDefaults,
        context: AnalysisOptionsContext,
        diagnostics: &mut Vec<OptionDiagnostic>,
    ) -> AnalysisSettings {
        let Self {
            return_type_inference,
            strict_generic_narrowing,
            narrow_unstable,
            strict_equality_semantics,
            respect_type_ignore_comments,
            allowed_unresolved_imports,
            replace_imports_with_any,
            block_scoped_declarations,
            strict_float,
            disable_fluid_specializations,
            sound_types,
            explicit_gradual,
            infer_unannotated_signatures,
            bivariant_private_attributes,
            bivariant_unused_type_parameters,
            precise_unsolved_typevars,
            checked_operator_operands,
            float_literal_types,
            precise_raising_literal_operations,
            qualified_class_attribute_names,
            lexical_return_callable_typevars,
            lexical_return_callable_typevars_in_typeshed,
            python_exception_tracking,
            truthy_exit_suppression,
            overlapping_condition_exempt_types,
            overlapping_condition_assume_truthy_instances,
            implicit_object_repr_exempt_types,
            implicit_object_repr_report_types,
            ignorable_return_value,
            must_use_return_value,
            dependency_groups,
            shipped_modules,
            exported_dependencies,
        } = self;

        let SoundTypesImplications {
            return_type_inference,
            infer_unannotated_signatures,
        } = SoundTypesImplications::resolve(
            *sound_types,
            *return_type_inference,
            *infer_unannotated_signatures,
        );

        let AnalysisSettings {
            return_type_inference: return_type_inference_default,
            strict_generic_narrowing: strict_generic_narrowing_default,
            narrow_unstable: narrow_unstable_default,
            strict_equality_semantics: strict_equality_semantics_default,
            respect_type_ignore_comments: respect_type_ignore_default,
            allowed_unresolved_imports: allowed_unresolved_imports_default,
            replace_imports_with_any: replace_imports_with_any_default,
            block_scoped_declarations: block_scoped_declarations_default,
            strict_float: strict_float_default,
            disable_fluid_specializations: disable_fluid_specializations_default,
            sound_types: sound_types_default,
            explicit_gradual: explicit_gradual_default,
            infer_unannotated_signatures: infer_unannotated_signatures_default,
            bivariant_private_attributes: bivariant_private_attributes_default,
            bivariant_unused_type_parameters: bivariant_unused_type_parameters_default,
            precise_unsolved_typevars: precise_unsolved_typevars_default,
            checked_operator_operands: checked_operator_operands_default,
            float_literal_types: float_literal_types_default,
            precise_raising_literal_operations: precise_raising_literal_operations_default,
            qualified_class_attribute_names: qualified_class_attribute_names_default,
            lexical_return_callable_typevars: lexical_return_callable_typevars_default,
            lexical_return_callable_typevars_in_typeshed:
                lexical_return_callable_typevars_in_typeshed_default,
            python_exception_tracking: python_exception_tracking_default,
            truthy_exit_suppression: truthy_exit_suppression_default,
            overlapping_condition_exempt_types: overlapping_condition_exempt_types_default,
            overlapping_condition_assume_truthy_instances:
                overlapping_condition_assume_truthy_instances_default,
            implicit_object_repr_exempt_types: implicit_object_repr_exempt_types_default,
            implicit_object_repr_report_types: implicit_object_repr_report_types_default,
            ignorable_return_value: ignorable_return_value_default,
            must_use_return_value: must_use_return_value_default,
            dependency_groups: dependency_groups_default,
            shipped_modules: shipped_modules_default,
            exported_dependencies: exported_dependencies_default,
            compatibility: _,
        } = AnalysisSettings::from_preset(defaults.preset);

        let allowed_unresolved_imports =
            if let Some(allowed_unresolved_imports) = allowed_unresolved_imports {
                build_module_glob_set(
                    db,
                    allowed_unresolved_imports,
                    "allowed_unresolved_imports",
                    context,
                )
                .unwrap_or_else(|error| {
                    diagnostics.extend(error.map(|error| *error));
                    ModuleGlobSet::empty()
                })
            } else {
                allowed_unresolved_imports_default
            };

        let replace_imports_with_any =
            if let Some(replace_imports_with_any) = replace_imports_with_any {
                build_module_glob_set(
                    db,
                    replace_imports_with_any,
                    "replace_imports_with_any",
                    context,
                )
                .unwrap_or_else(|error| {
                    diagnostics.extend(error.map(|error| *error));
                    ModuleGlobSet::empty()
                })
            } else {
                replace_imports_with_any_default
            };

        AnalysisSettings {
            return_type_inference: return_type_inference.unwrap_or(return_type_inference_default),
            strict_generic_narrowing: strict_generic_narrowing
                .unwrap_or(strict_generic_narrowing_default),
            narrow_unstable: narrow_unstable.unwrap_or(narrow_unstable_default),
            strict_equality_semantics: strict_equality_semantics
                .unwrap_or(strict_equality_semantics_default),
            respect_type_ignore_comments: respect_type_ignore_comments
                .unwrap_or(respect_type_ignore_default),
            allowed_unresolved_imports,
            replace_imports_with_any,
            block_scoped_declarations: block_scoped_declarations
                .unwrap_or(block_scoped_declarations_default),
            strict_float: strict_float.unwrap_or(strict_float_default),
            disable_fluid_specializations: disable_fluid_specializations
                .unwrap_or(disable_fluid_specializations_default),
            sound_types: sound_types.unwrap_or(sound_types_default),
            explicit_gradual: explicit_gradual.unwrap_or(explicit_gradual_default),
            infer_unannotated_signatures: infer_unannotated_signatures
                .unwrap_or(infer_unannotated_signatures_default),
            bivariant_private_attributes: bivariant_private_attributes
                .unwrap_or(bivariant_private_attributes_default),
            bivariant_unused_type_parameters: bivariant_unused_type_parameters
                .unwrap_or(bivariant_unused_type_parameters_default),
            precise_unsolved_typevars: precise_unsolved_typevars
                .unwrap_or(precise_unsolved_typevars_default),
            checked_operator_operands: checked_operator_operands
                .unwrap_or(checked_operator_operands_default),
            float_literal_types: float_literal_types.unwrap_or(float_literal_types_default),
            precise_raising_literal_operations: precise_raising_literal_operations
                .unwrap_or(precise_raising_literal_operations_default),
            qualified_class_attribute_names: qualified_class_attribute_names
                .unwrap_or(qualified_class_attribute_names_default),
            lexical_return_callable_typevars: lexical_return_callable_typevars
                .unwrap_or(lexical_return_callable_typevars_default),
            lexical_return_callable_typevars_in_typeshed:
                lexical_return_callable_typevars_in_typeshed
                    .unwrap_or(lexical_return_callable_typevars_in_typeshed_default),
            python_exception_tracking: python_exception_tracking
                .unwrap_or(python_exception_tracking_default),
            truthy_exit_suppression: truthy_exit_suppression
                .unwrap_or(truthy_exit_suppression_default),
            overlapping_condition_exempt_types: overlapping_condition_exempt_types
                .as_ref()
                .map(|types| {
                    build_class_name_list(
                        db,
                        types,
                        "overlapping-condition-exempt-types",
                        diagnostics,
                    )
                })
                .unwrap_or(overlapping_condition_exempt_types_default),
            overlapping_condition_assume_truthy_instances:
                overlapping_condition_assume_truthy_instances
                    .unwrap_or(overlapping_condition_assume_truthy_instances_default),
            implicit_object_repr_exempt_types: implicit_object_repr_exempt_types
                .as_ref()
                .map(|types| {
                    build_class_name_list(
                        db,
                        types,
                        "implicit-object-repr-exempt-types",
                        diagnostics,
                    )
                })
                .unwrap_or(implicit_object_repr_exempt_types_default),
            implicit_object_repr_report_types: implicit_object_repr_report_types
                .as_ref()
                .map(|types| {
                    build_class_name_list(
                        db,
                        types,
                        "implicit-object-repr-report-types",
                        diagnostics,
                    )
                })
                .unwrap_or(implicit_object_repr_report_types_default),
            ignorable_return_value: ignorable_return_value
                .as_ref()
                .map(|names| {
                    build_declaration_name_list(db, names, "ignorable-return-value", diagnostics)
                })
                .unwrap_or(ignorable_return_value_default),
            must_use_return_value: must_use_return_value
                .as_ref()
                .map(|names| {
                    build_declaration_name_list(db, names, "must-use-return-value", diagnostics)
                })
                .unwrap_or(must_use_return_value_default),
            dependency_groups: dependency_groups
                .as_ref()
                .map(|groups| groups.iter().map(|group| Box::from(&***group)).collect())
                .or(dependency_groups_default),
            shipped_modules: shipped_modules
                .as_ref()
                .map(|modules| {
                    modules
                        .iter()
                        .map(|module| Box::from(&***module))
                        .collect::<Box<[Box<str>]>>()
                })
                .or(shipped_modules_default),
            exported_dependencies: exported_dependencies
                .as_ref()
                .map(|exported| {
                    exported
                        .iter()
                        .map(|name| Box::from(&***name))
                        .collect::<Box<[Box<str>]>>()
                })
                .or(exported_dependencies_default),
            compatibility: defaults.compatibility,
        }
    }
}

/// Whether `name` is spelled like a dotted python name, `decimal.Decimal` or `int`.
fn is_dotted_name(name: &str) -> bool {
    name.split('.').all(|segment| {
        let mut chars = segment.chars();
        chars
            .next()
            .is_some_and(|first| first.is_alphabetic() || first == '_')
            && chars.all(|char| char.is_alphanumeric() || char == '_')
    })
}

/// Collect a list of configured class names, rejecting entries that are not spelled like one.
///
/// Only the spelling is checked. Whether a well-formed name resolves to a class that exists is
/// not — an entry that resolves to nothing simply never matches, the same way a well-formed glob
/// that matches no module is not an error.
fn build_class_name_list(
    db: &dyn Db,
    names: &[RangedValue<String>],
    option_name: &'static str,
    diagnostics: &mut Vec<OptionDiagnostic>,
) -> Box<[Box<str>]> {
    let mut collected = Vec::with_capacity(names.len());
    for name in names {
        if is_dotted_name(name) {
            collected.push(Box::from(&***name));
        } else {
            // Fatal, like every other diagnostic in this vec — `Options::to_settings` turns the
            // first analysis diagnostic into a `ToSettingsError` regardless of its severity, and
            // that is the same treatment a malformed `allowed-unresolved-imports` glob gets.
            diagnostics.push(
                OptionDiagnostic::new(
                    DiagnosticId::InvalidClassName,
                    format!("`{}` is not a class name", &***name),
                    Severity::Error,
                )
                .with_source_sub(
                    db,
                    name,
                    "class name",
                    option_name,
                    "Expected a bare or qualified class name, such as `int` or `decimal.Decimal`",
                ),
            );
        }
    }
    collected.into_boxed_slice()
}

/// Collect a list of configured declaration names, rejecting entries that are not spelled like
/// one.
///
/// Whether a well-formed name names a declaration is a question for the type checker, which asks
/// it once the environment is known, see [`return_value_marker_diagnostics`].
fn build_declaration_name_list(
    db: &dyn Db,
    names: &[RangedValue<String>],
    option_name: &'static str,
    diagnostics: &mut Vec<OptionDiagnostic>,
) -> Box<[Box<str>]> {
    let mut collected = Vec::with_capacity(names.len());
    for name in names {
        if is_dotted_name(name) {
            collected.push(Box::from(&***name));
        } else {
            diagnostics.push(
                OptionDiagnostic::new(
                    DiagnosticId::InvalidDeclarationName,
                    format!("`{}` is not a declaration name", &***name),
                    Severity::Error,
                )
                .with_source_sub(
                    db,
                    name,
                    "declaration name",
                    option_name,
                    "Expected the dotted name of a module, class or function, such as `requests.post`",
                ),
            );
        }
    }
    collected.into_boxed_slice()
}

/// The entries of `ignorable-return-value` and `must-use-return-value`, top level and in
/// overrides, that name no module, class or function in the project's environment.
///
/// These are warnings rather than errors: an entry names a declaration of an installed package,
/// and an environment that lacks the package, or a version of it that lacks the declaration,
/// still checks.
pub(crate) fn return_value_marker_diagnostics(
    db: &dyn Db,
    options: &Options,
    env: &ProgramEnvironment<'_>,
) -> Vec<OptionDiagnostic> {
    let mut tables: Vec<&AnalysisOptions> = options.analysis.iter().collect();
    if let Some(overrides) = &options.overrides {
        tables.extend(
            overrides
                .0
                .iter()
                .filter_map(|r#override| r#override.analysis.as_ref()),
        );
    }
    let mut diagnostics = Vec::new();
    for table in tables {
        for names in [&table.ignorable_return_value, &table.must_use_return_value] {
            for name in names.iter().flatten() {
                if !is_dotted_name(name) || names_a_marked_declaration(db, env, name) {
                    continue;
                }
                diagnostics.push(
                    OptionDiagnostic::new(
                        DiagnosticId::UnresolvedDeclarationName,
                        format!("`{}` names no module, class or function", &***name),
                        Severity::Warning,
                    )
                    .at(db, name, None),
                );
            }
        }
    }
    diagnostics
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AnalysisOptionsContext {
    TopLevel,
    Override,
}

fn build_module_glob_set(
    db: &dyn Db,
    patterns: &[RangedValue<String>],
    option_name: &str,
    context: AnalysisOptionsContext,
) -> Result<ModuleGlobSet, Option<Box<OptionDiagnostic>>> {
    let mut builder = ModuleGlobSetBuilder::new();
    let severity = match context {
        AnalysisOptionsContext::TopLevel => Severity::Error,
        AnalysisOptionsContext::Override => Severity::Warning,
    };

    for glob in patterns {
        if let Err(error) = builder.add(glob) {
            if context == AnalysisOptionsContext::Override {
                // Overrides inherit global patterns. Both sets were checked before merging.
                return Err(None);
            }
            let diagnostic =
                OptionDiagnostic::invalid_module_glob(db, glob, option_name, error, severity);
            return Err(Some(Box::new(diagnostic)));
        }
    }

    builder.build().map_err(|_| {
        let diagnostic = OptionDiagnostic::new(
            DiagnosticId::InvalidGlob,
            "The `{option_name}` patterns resulted in a regex that is too large".to_string(),
            severity,
        );

        Some(Box::new(diagnostic.sub(SubDiagnostic::new(
            SubDiagnosticSeverity::Info,
            format_args!(
                "Please open an issue at {ISSUE_TRACKER_URL}/new \
                and share the patterns that caused the error.",
            ),
        ))))
    })
}

/// Configuration override that applies to specific files based on glob patterns.
///
/// An override allows you to apply different rule configurations to specific
/// files or directories. Multiple overrides can match the same file, with
/// later overrides take precedence. Override rules take precedence over global
/// rules for matching files.
///
/// For example, to relax enforcement of rules in test files:
///
/// ```toml
/// [[tool.ty.overrides]]
/// include = ["tests/**", "**/test_*.py"]
///
/// [tool.ty.overrides.rules]
/// missing-attribute = "warn"
/// ```
///
/// Or, to ignore a rule in generated files but retain enforcement in an important file:
///
/// ```toml
/// [[tool.ty.overrides]]
/// include = ["generated/**"]
/// exclude = ["generated/important.py"]
///
/// [tool.ty.overrides.rules]
/// missing-attribute = "ignore"
/// ```
#[derive(
    Debug,
    Default,
    Clone,
    PartialEq,
    Eq,
    Combine,
    Serialize,
    Deserialize,
    RustDoc,
    get_size2::GetSize,
)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct OverridesOptions(Vec<RangedValue<OverrideOptions>>);

impl OptionsMetadata for OverridesOptions {
    fn documentation() -> Option<&'static str> {
        Some(<Self as RustDoc>::rust_doc())
    }

    fn kind() -> OptionSetKind {
        OptionSetKind::Array {
            example: r#"include = ["src"]"#,
        }
    }

    fn record(visit: &mut dyn Visit) {
        OptionSet::of::<OverrideOptions>().record(visit);
    }
}

impl Deref for OverridesOptions {
    type Target = [RangedValue<OverrideOptions>];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(
    Debug,
    Default,
    Clone,
    Eq,
    PartialEq,
    Combine,
    Serialize,
    Deserialize,
    OptionsMetadata,
    get_size2::GetSize,
)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct OverrideOptions {
    /// A list of file and directory patterns to include for this override.
    ///
    /// The `include` option follows a similar syntax to `.gitignore` but reversed:
    /// Including a file or directory will make it so that it (and its contents)
    /// are affected by this override.
    ///
    /// If not specified, defaults to `["**"]` (matches all files).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"null"#,
        value_type = r#"list[str]"#,
        example = r#"
            [[tool.ty.overrides]]
            include = [
                "src",
                "tests",
            ]
        "#
    )]
    include: Option<RangedValue<Vec<RelativeGlobPattern>>>,

    /// A list of file and directory patterns to exclude from this override.
    ///
    /// Patterns follow a syntax similar to `.gitignore`.
    /// Exclude patterns take precedence over include patterns within the same override.
    ///
    /// If not specified, defaults to `[]` (excludes no files).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"null"#,
        value_type = r#"list[str]"#,
        example = r#"
            [[tool.ty.overrides]]
            exclude = [
                "generated",
                "*.proto",
                "tests/fixtures/**",
                "!tests/fixtures/important.py"  # Include this one file
            ]
        "#
    )]
    exclude: Option<RangedValue<Vec<RelativeGlobPattern>>>,

    /// Rule overrides for files matching the include/exclude patterns.
    ///
    /// These rules will be merged with the global rules, with override rules
    /// taking precedence for matching files. You can set rules to different
    /// severity levels or disable them entirely.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"{...}"#,
        value_type = r#"dict[RuleName | "all", "ignore" | "warn" | "error"]"#,
        example = r#"
            [[tool.ty.overrides]]
            include = ["src"]

            [tool.ty.overrides.rules]
            possibly-unresolved-reference = "ignore"
        "#
    )]
    rules: Option<Rules>,

    #[serde(skip_serializing_if = "Option::is_none")]
    #[option_group]
    analysis: Option<AnalysisOptions>,

    /// How long a line may be: the width `by format` wraps lines to, and the length the lint rules
    /// about long lines allow.
    ///
    /// Only basedpython's configuration sets it, a `basedpython.toml` or a `[tool.basedpython]`. It
    /// has no effect in a `ty.toml` or a `[tool.ty]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = "88",
        value_type = "int",
        example = r#"
            line-length = 120
        "#
    )]
    line_length: Option<LinterOption<LineLength>>,

    /// How many spaces a level of indentation is, for `by format` and for the width of a tab.
    ///
    /// Only basedpython's configuration sets it, a `basedpython.toml` or a `[tool.basedpython]`. It
    /// has no effect in a `ty.toml` or a `[tool.ty]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = "4",
        value_type = "int",
        example = r#"
            indent-width = 2
        "#
    )]
    indent_width: Option<LinterOption<IndentWidth>>,

    /// Configures `by lint`. These are the options of
    /// [ruff's `lint` table](https://docs.astral.sh/ruff/settings/#lint).
    ///
    /// Only basedpython's configuration sets it, a `basedpython.toml` or a `[tool.basedpython]`. It
    /// has no effect in a `ty.toml` or a `[tool.ty]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"{...}"#,
        value_type = "dict",
        scope = "lint",
        example = r#"
            select = ["E", "F", "I"]
        "#
    )]
    lint: Option<LinterOption<LintOptions>>,

    /// Configures `by format`. These are the options of
    /// [ruff's `format` table](https://docs.astral.sh/ruff/settings/#format).
    ///
    /// Only basedpython's configuration sets it, a `basedpython.toml` or a `[tool.basedpython]`. It
    /// has no effect in a `ty.toml` or a `[tool.ty]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[option(
        default = r#"{...}"#,
        value_type = "dict",
        scope = "format",
        example = r#"
            quote-style = "single"
        "#
    )]
    format: Option<LinterOption<FormatOptions>>,
}

impl OverrideOptions {
    /// the files it applies to, and what it sets of `by lint` and `by format`. `None` where it
    /// sets nothing of either
    pub(crate) fn linter_options(
        &self,
        project_root: &SystemPath,
        system: &dyn System,
    ) -> anyhow::Result<Option<(IncludeExcludeFilter, LinterOptions)>> {
        if !self.configures_linter() {
            return Ok(None);
        }
        let files = file_filter(
            self.include.as_deref(),
            self.exclude.as_deref(),
            &[],
            IncludeFilterBuilder::files_only(),
            project_root,
            system,
        )?;
        Ok(Some((
            files,
            LinterOptions {
                line_length: self.line_length.clone(),
                indent_width: self.indent_width.clone(),
                lint: self.lint.clone(),
                format: self.format.clone(),
            },
        )))
    }

    fn lint(db: &dyn Db, section: &RangedValue<Self>, diagnostics: &mut Vec<OptionDiagnostic>) {
        if let Some(rules) = &section.rules {
            rules.lint(db, diagnostics);
        }
        if let Some(analysis) = &section.analysis {
            analysis.lint_override(db, diagnostics);
        }
        if section.is_empty() {
            let mut diagnostic = OptionDiagnostic::new(
                DiagnosticId::UselessOverridesSection,
                "Useless `overrides` section".to_string(),
                Severity::Warning,
            );

            diagnostic = if section.rules.is_none()
                && section.analysis.is_none()
                && !section.configures_linter()
            {
                diagnostic = diagnostic.sub(SubDiagnostic::new(
                    SubDiagnosticSeverity::Info,
                    "It has no `rules`, `analysis`, `lint` or `format` table",
                ));
                diagnostic.sub(SubDiagnostic::new(
                    SubDiagnosticSeverity::Info,
                    "Add a `[overrides.rules]` or `[overrides.analysis]` table...",
                ))
            } else {
                if section.rules.is_some() {
                    diagnostic = diagnostic.sub(SubDiagnostic::new(
                        SubDiagnosticSeverity::Info,
                        "The `rules` table is empty",
                    ));
                    diagnostic = diagnostic.sub(SubDiagnostic::new(
                        SubDiagnosticSeverity::Info,
                        "Add a rule to `[overrides.rules]` to override specific rules...",
                    ));
                }

                if section.analysis.is_some() {
                    diagnostic = diagnostic.sub(SubDiagnostic::new(
                        SubDiagnosticSeverity::Info,
                        "The `analysis` table is empty",
                    ));
                }

                diagnostic
            };

            diagnostic = diagnostic.sub(SubDiagnostic::new(
                SubDiagnosticSeverity::Info,
                "or remove the `[[overrides]]` section if there's nothing to override",
            ));

            diagnostics.push(diagnostic.at(
                db,
                section,
                Some("This overrides section overrides no settings"),
            ));
            return;
        }

        let include_missing = section.include.is_none();
        let exclude_empty = section
            .exclude
            .as_ref()
            .is_none_or(|exclude| exclude.is_empty());

        if include_missing && exclude_empty {
            // Neither include nor exclude specified - applies to all files
            let mut diagnostic = OptionDiagnostic::new(
                DiagnosticId::UnnecessaryOverridesSection,
                "Unnecessary `overrides` section".to_string(),
                Severity::Warning,
            );

            diagnostic = if section.exclude.is_none() {
                diagnostic.sub(SubDiagnostic::new(
                    SubDiagnosticSeverity::Info,
                    "It has no `include` or `exclude` option restricting the files",
                ))
            } else {
                diagnostic.sub(SubDiagnostic::new(
                    SubDiagnosticSeverity::Info,
                    "It has no `include` option and `exclude` is empty",
                ))
            };

            diagnostic = diagnostic.sub(SubDiagnostic::new(
                SubDiagnosticSeverity::Info,
                "Restrict the files by adding a pattern to `include` or `exclude`...",
            ));

            diagnostic = diagnostic.sub(SubDiagnostic::new(
                SubDiagnosticSeverity::Info,
                "or remove the `[[overrides]]` section \
                and merge the configuration into the root `[rules]` table \
                if the configuration should apply to all files",
            ));

            diagnostics.push(diagnostic.at(
                db,
                section,
                Some("This overrides section applies to all files"),
            ));
        }
    }

    /// whether it sets nothing
    fn is_empty(&self) -> bool {
        self.checks_as_the_project() && !self.configures_linter()
    }

    /// whether it sets anything of `by lint` or `by format`
    fn configures_linter(&self) -> bool {
        self.line_length.is_some()
            || self.indent_width.is_some()
            || self.lint.is_some()
            || self.format.is_some()
    }

    /// whether it sets nothing of `by check`
    fn checks_as_the_project(&self) -> bool {
        self.rules.as_ref().is_none_or(Rules::is_empty)
            && self
                .analysis
                .as_ref()
                .is_none_or(|analysis| *analysis == AnalysisOptions::default())
    }

    fn to_override(
        &self,
        db: &dyn Db,
        project_root: &SystemPath,
        defaults: SettingsDefaults,
        global_rules: Option<&Rules>,
        global_analysis: Option<&AnalysisOptions>,
        diagnostics: &mut Vec<OptionDiagnostic>,
    ) -> Result<Option<Override>, Box<OptionDiagnostic>> {
        if self.checks_as_the_project() {
            return Ok(None);
        }

        let include = build_include_filter(
            db,
            project_root,
            self.include.as_ref(),
            GlobFilterContext::Overrides,
            diagnostics,
        )?;

        let exclude = build_exclude_filter(
            db,
            project_root,
            self.exclude.as_ref(),
            &[],
            GlobFilterContext::Overrides,
            diagnostics,
        )?;

        let files = IncludeExcludeFilter::new(include, exclude);

        // Merge global rules with override rules, with override rules taking precedence
        let mut merged_rules = self.rules.clone().unwrap_or_default();

        if let Some(global_rules) = global_rules {
            merged_rules = merged_rules.combine(global_rules.clone());
        }

        // Convert merged rules to rule selection
        let rule_selection = merged_rules.to_rule_selection(db, defaults, diagnostics);

        let mut merged_analysis = self.analysis.clone().unwrap_or_default();

        if let Some(global_analysis) = global_analysis {
            merged_analysis = merged_analysis.combine(global_analysis.clone());
        }

        let analysis = merged_analysis.to_settings(
            db,
            defaults,
            AnalysisOptionsContext::Override,
            diagnostics,
        );

        let override_instance = Override {
            files,
            options: Arc::new(InnerOverrideOptions {
                rules: self.rules.clone(),
                analysis: self.analysis.clone(),
            }),
            settings: Arc::new(OverrideSettings {
                rules: rule_selection,
                analysis,
            }),
        };

        Ok(Some(override_instance))
    }
}

/// The options for an override but without the include/exclude patterns.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Combine, get_size2::GetSize)]
pub(crate) struct InnerOverrideOptions {
    /// Raw rule options as specified in the configuration.
    /// Used when multiple overrides match a file and need to be merged.
    pub(crate) rules: Option<Rules>,

    pub(crate) analysis: Option<AnalysisOptions>,
}

/// A failure to resolve a project's or standalone script's program settings.
#[derive(Debug, Error)]
pub enum ToProgramSettingsError {
    /// The explicitly configured Python environment could not be resolved.
    #[error(transparent)]
    PythonEnvironment(SitePackagesDiscoveryError),

    /// No explicitly configured Python environment was available, and discovery failed.
    #[error("Failed to discover local Python environment")]
    PythonEnvironmentDiscovery(#[source] SitePackagesDiscoveryError),

    /// The resolved Python environment did not contain usable site-packages directories.
    #[error("Failed to discover the site-packages directory")]
    SitePackagesDiscovery(#[source] SitePackagesDiscoveryError),

    /// One of the configured Python module search paths could not be resolved.
    #[error(transparent)]
    SearchPaths(#[from] SearchPathSettingsError),
}

impl ToProgramSettingsError {
    /// Returns the program-settings error without its optional diagnostic detail.
    pub(crate) fn message(&self) -> String {
        self.to_string()
    }

    /// Returns details for failures whose message only identifies the failed operation.
    pub(crate) fn hint(&self) -> Option<String> {
        match self {
            Self::PythonEnvironmentDiscovery(error) | Self::SitePackagesDiscovery(error) => {
                Some(error.to_string())
            }
            Self::PythonEnvironment(_) | Self::SearchPaths(_) => None,
        }
    }

    pub(crate) fn setting_source<'a>(
        &self,
        options: &'a Options,
    ) -> Option<(&'a ValueSource, Option<TextRange>)> {
        let environment = options.environment.as_ref()?;

        match self {
            Self::PythonEnvironment(_) | Self::SitePackagesDiscovery(_) => environment
                .python
                .as_ref()
                .map(|setting| (setting.source(), setting.range())),
            Self::SearchPaths(
                SearchPathSettingsError::FailedToReadVersionsFile { .. }
                | SearchPathSettingsError::VersionsParseError(_),
            ) => environment
                .typeshed
                .as_ref()
                .map(|setting| (setting.source(), setting.range())),
            Self::PythonEnvironmentDiscovery(_)
            | Self::SearchPaths(SearchPathSettingsError::InvalidSearchPath(_)) => None,
        }
    }
}

/// Error returned when the settings can't be resolved because of a hard error.
#[derive(Debug)]
pub struct ToSettingsError {
    diagnostic: Box<OptionDiagnostic>,
    output_format: OutputFormat,
    color: bool,
}

impl ToSettingsError {
    pub(crate) fn pretty<'a>(&'a self, db: &'a dyn Db) -> impl fmt::Display + use<'a> {
        fmt::from_fn(move |f| {
            let display_config =
                DisplayDiagnosticConfig::new(ProgramIdentity::BASEDPYTHON).color(self.color);

            write!(
                f,
                "{}",
                self.output_format
                    .display(db, &display_config, &[self.diagnostic.to_diagnostic()])
            )
        })
    }

    pub(crate) fn into_diagnostic(self) -> OptionDiagnostic {
        *self.diagnostic
    }
}

impl Display for ToSettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.diagnostic.message)
    }
}

impl std::error::Error for ToSettingsError {}

#[cfg(feature = "schemars")]
mod schema {
    impl super::Options {
        /// the json schema of everything the options may hold, the one `ty.schema.json` is
        /// generated from: a configuration file's whole contents, or a `pyproject.toml`'s table of
        /// them
        pub fn root_schema() -> schemars::Schema {
            schemars::generate::SchemaSettings::draft07()
                .into_generator()
                .into_root_schema_for::<Self>()
        }
    }

    impl schemars::JsonSchema for super::Rules {
        fn schema_name() -> std::borrow::Cow<'static, str> {
            std::borrow::Cow::Borrowed("Rules")
        }

        fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
            use serde_json::{Map, Value};

            let registry = ty_python_semantic::default_lint_registry();
            let level_schema = generator.subschema_for::<super::Level>();

            let mut properties: Map<String, Value> = registry
                .lints()
                .iter()
                .map(|lint| {
                    let mut schema = schemars::Schema::default();
                    let object = schema.ensure_object();
                    object.insert(
                        "title".to_string(),
                        Value::String(lint.summary().to_string()),
                    );
                    object.insert(
                        "description".to_string(),
                        Value::String(lint.documentation()),
                    );
                    if lint.status.is_deprecated() {
                        object.insert("deprecated".to_string(), Value::Bool(true));
                    }
                    object.insert(
                        "default".to_string(),
                        Value::String(lint.default_level.to_string()),
                    );
                    object.insert(
                        "oneOf".to_string(),
                        Value::Array(vec![level_schema.clone().into()]),
                    );

                    (lint.name().to_string(), schema.into())
                })
                .collect();

            let mut all_schema = schemars::Schema::default();
            let all = all_schema.ensure_object();
            all.insert(
                "title".to_string(),
                Value::String("set the default severity level for all rules".to_string()),
            );
            all.insert(
                "description".to_string(),
                Value::String(
                    "Configure a default severity level for all rules. \
                        Individual rule settings override this default."
                        .to_string(),
                ),
            );
            all.insert(
                "oneOf".to_string(),
                Value::Array(vec![level_schema.clone().into()]),
            );

            properties.insert("all".to_string(), all_schema.into());

            let mut schema = schemars::json_schema!({ "type": "object" });
            let object = schema.ensure_object();
            object.insert("properties".to_string(), Value::Object(properties));
            // Allow unknown rules: ty will warn about them. It gives a better experience when using an older
            // ty version because the schema will not deny rules that have been removed in newer versions.
            object.insert("additionalProperties".to_string(), level_schema.into());

            schema
        }
    }

    impl schemars::JsonSchema for super::CommonAliases {
        fn schema_name() -> std::borrow::Cow<'static, str> {
            std::borrow::Cow::Borrowed("CommonAliases")
        }

        fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
            schemars::json_schema!({
                "type": "object",
                "additionalProperties": { "type": "string" },
            })
        }
    }
}

#[derive(Error, Debug)]
pub enum TyTomlError {
    #[error(transparent)]
    TomlSyntax(#[from] toml::de::Error),
}

#[derive(Debug, PartialEq, Eq, Clone, get_size2::GetSize)]
pub struct OptionDiagnostic {
    id: DiagnosticId,
    message: String,
    concise_message: Option<String>,
    severity: Severity,
    annotation: Option<Annotation>,
    sub: Vec<SubDiagnostic>,
}

impl OptionDiagnostic {
    fn new(id: DiagnosticId, message: String, severity: Severity) -> Self {
        Self {
            id,
            message,
            concise_message: None,
            severity,
            annotation: None,
            sub: Vec::new(),
        }
    }

    fn invalid_module_glob(
        db: &dyn Db,
        glob: &RangedValue<String>,
        option_name: &str,
        error: ModuleGlobError,
        severity: Severity,
    ) -> Self {
        Self::new(
            DiagnosticId::InvalidGlob,
            format!("Invalid glob pattern `{error}`"),
            severity,
        )
        .with_source_sub(db, glob, "glob", option_name, error)
    }

    #[must_use]
    fn with_message(self, message: impl Display) -> Self {
        OptionDiagnostic {
            message: message.to_string(),
            ..self
        }
    }

    #[must_use]
    fn with_concise_message(self, message: impl Display) -> Self {
        OptionDiagnostic {
            concise_message: Some(message.to_string()),
            ..self
        }
    }

    #[must_use]
    fn with_annotation(self, annotation: Option<Annotation>) -> Self {
        OptionDiagnostic { annotation, ..self }
    }

    fn at<T>(self, db: &dyn Db, value: &RangedValue<T>, label: Option<&'static str>) -> Self {
        let annotation = value.source().file(db).map(|file| {
            let annotation =
                Annotation::primary(Span::from(file).with_optional_range(value.range()));
            if let Some(label) = label {
                annotation.message(label)
            } else {
                annotation
            }
        });
        self.with_annotation(annotation)
    }

    fn with_source_sub<T>(
        mut self,
        db: &dyn Db,
        value: &RangedValue<T>,
        value_label: &str,
        option_name: &str,
        err: impl Display,
    ) -> Self {
        match value.source() {
            ValueSource::File(_) | ValueSource::ScriptMetadata(_) => {
                if let Some(file) = value.source().file(db) {
                    let concise_message = std::mem::take(&mut self.message);
                    self.with_concise_message(concise_message)
                        .with_message(format_args!("Invalid {value_label}"))
                        .with_annotation(Some(
                            Annotation::primary(
                                Span::from(file).with_optional_range(value.range()),
                            )
                            .message(err.to_string()),
                        ))
                } else {
                    self.sub(SubDiagnostic::new(
                        SubDiagnosticSeverity::Info,
                        format!(
                            "The {value_label} is defined in the `{option_name}` option \
                            in your configuration file"
                        ),
                    ))
                }
            }
            ValueSource::Cli => self.sub(SubDiagnostic::new(
                SubDiagnosticSeverity::Info,
                "The {value_label} was specified on the CLI",
            )),
            ValueSource::Editor => self.sub(SubDiagnostic::new(
                SubDiagnosticSeverity::Info,
                "The {value_label} was specified in the editor settings.",
            )),
            ValueSource::UvMetadata => self.sub(SubDiagnostic::new(
                SubDiagnosticSeverity::Info,
                format!("The {value_label} was provided by uv metadata."),
            )),
        }
    }

    #[must_use]
    fn sub(mut self, sub: SubDiagnostic) -> Self {
        self.sub.push(sub);
        self
    }

    pub(crate) fn to_diagnostic(&self) -> Diagnostic {
        let mut diag = Diagnostic::new(self.id, self.severity, &self.message);

        if let Some(concise_message) = &self.concise_message {
            diag.set_concise_message(concise_message);
        }

        if let Some(annotation) = self.annotation.clone() {
            diag.annotate(annotation);
        }

        for sub in &self.sub {
            diag.sub(sub.clone());
        }

        diag
    }
}

trait OrDefault {
    type Target: ToOwned;

    fn or_default(&self) -> Cow<'_, Self::Target>;
}

impl<T> OrDefault for Option<T>
where
    T: Default + ToOwned<Owned = T>,
{
    type Target = T;

    fn or_default(&self) -> Cow<'_, Self::Target> {
        match self {
            Some(value) => Cow::Borrowed(value),
            None => Cow::Owned(T::default()),
        }
    }
}
