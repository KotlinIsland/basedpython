use std::sync::Arc;

use ruff_db::files::File;
use ruff_db::system::{SystemPath, SystemPathBuf};
use ty_combine::Combine;
use ty_python_semantic::lint::RuleSelection;
use ty_python_semantic::{AnalysisSettings, ExperimentalSettings};

use crate::metadata::options::{
    AnalysisOptionsContext, InnerOverrideOptions, Options, OutputFormat, SettingsDefaults,
};
use crate::script::inline_script_options;

use crate::glob::{GlobFilterCheckMode, IncludeResult};
use crate::{Db, glob::IncludeExcludeFilter};

/// The resolved [`super::Options`] for the project.
///
/// Unlike [`super::Options`], the struct has default values filled in and
/// uses representations that are optimized for reads (instead of preserving the source representation).
/// It's also not required that this structure precisely resembles the TOML schema, although
/// it's encouraged to use a similar structure.
///
/// It's worth considering to adding a salsa query for specific settings to
/// limit the blast radius when only some settings change. For example,
/// changing the terminal settings shouldn't invalidate any core type-checking queries.
/// This can be achieved by adding a salsa query for the type checking specific settings.
///
/// Settings that are part of [`ty_python_core::program::ProgramSettings`] are not included here.
#[derive(Clone, Debug, Eq, PartialEq, get_size2::GetSize)]
pub struct Settings {
    pub(super) baseline: Option<SystemPathBuf>,
    pub(super) rules: Arc<RuleSelection>,
    pub(super) terminal: TerminalSettings,
    pub(super) src: SrcSettings,
    pub(super) build: BuildSettings,
    pub(super) analysis: AnalysisSettings,
    pub(super) experimental: ExperimentalSettings,
    pub(super) editor: EditorSettings,

    /// Settings for configuration overrides that apply to specific file patterns.
    ///
    /// Each override can specify include/exclude patterns and rule configurations
    /// that apply to matching files. Multiple overrides can match the same file,
    /// with later overrides taking precedence.
    pub(super) overrides: Vec<Override>,
}

impl Settings {
    pub fn baseline(&self) -> Option<&SystemPath> {
        self.baseline.as_deref()
    }

    fn rules(&self) -> &RuleSelection {
        &self.rules
    }

    pub fn src(&self) -> &SrcSettings {
        &self.src
    }

    pub fn build(&self) -> &BuildSettings {
        &self.build
    }

    pub(crate) fn to_rules(&self) -> Arc<RuleSelection> {
        self.rules.clone()
    }

    pub fn terminal(&self) -> &TerminalSettings {
        &self.terminal
    }

    fn overrides(&self) -> &[Override] {
        &self.overrides
    }

    pub fn analysis(&self) -> &AnalysisSettings {
        &self.analysis
    }

    /// The experimental features the project opted in to.
    ///
    /// Project-wide, and deliberately not part of [`OverrideSettings`]: an
    /// experimental feature is a language feature, and a module's meaning cannot
    /// depend on which file is asking about it.
    pub(crate) fn experimental(&self) -> &ExperimentalSettings {
        &self.experimental
    }

    pub fn editor(&self) -> &EditorSettings {
        &self.editor
    }
}

/// The resolved `[tool.ty.editor]` options.
#[derive(Debug, Default, Clone, PartialEq, Eq, get_size2::GetSize)]
pub struct EditorSettings {
    /// The modules a name is a common alias of, paired with the alias and sorted by it.
    ///
    /// These are only the aliases the project configured. The ones the editor knows on its own
    /// live with the feature that offers them, in `ty_ide`.
    common_aliases: Box<[(Box<str>, Box<str>)]>,
}

impl EditorSettings {
    pub(super) fn new<'a>(common_aliases: impl Iterator<Item = (&'a str, &'a str)>) -> Self {
        let mut common_aliases: Box<[(Box<str>, Box<str>)]> = common_aliases
            .map(|(alias, module)| (Box::from(alias), Box::from(module)))
            .collect();
        // `common_alias` looks these up by binary search
        common_aliases.sort_by(|(left, _), (right, _)| left.cmp(right));
        Self { common_aliases }
    }

    /// The module the project configured `alias` to name, if it configured one.
    pub fn common_alias(&self, alias: &str) -> Option<&str> {
        self.common_aliases
            .binary_search_by(|(configured, _)| (**configured).cmp(alias))
            .ok()
            .and_then(|found| self.common_aliases.get(found))
            .map(|(_, module)| &**module)
    }

    /// Every alias the project configured, paired with the module it names, in alias order.
    pub fn common_aliases(&self) -> impl ExactSizeIterator<Item = (&str, &str)> {
        self.common_aliases
            .iter()
            .map(|(alias, module)| (&**alias, &**module))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub struct TerminalSettings {
    pub output_format: OutputFormat,
    pub error_on_warning: bool,
}

impl Default for TerminalSettings {
    fn default() -> Self {
        Self {
            output_format: OutputFormat::default(),
            error_on_warning: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub struct SrcSettings {
    pub respect_ignore_files: bool,
    pub(crate) exclude_scripts: bool,
    pub(crate) files: IncludeExcludeFilter,
}
impl SrcSettings {
    /// Whether this file is part of the project's own source.
    ///
    /// The file set the checker walks is derived from this; a build asks it too,
    /// so that a file the project excludes from itself does not turn up in what
    /// the project ships.
    pub(crate) fn is_file_included(&self, path: &SystemPath) -> bool {
        matches!(
            self.files
                .is_file_included(path, GlobFilterCheckMode::Adhoc),
            IncludeResult::Included { .. }
        )
    }

    /// Whether a walk should descend into this directory.
    pub(crate) fn is_directory_included(&self, path: &SystemPath) -> bool {
        !matches!(
            self.files
                .is_directory_maybe_included(path, GlobFilterCheckMode::Adhoc),
            IncludeResult::Excluded
        )
    }

    pub(crate) fn default(project_root: &SystemPath) -> Self {
        Self {
            respect_ignore_files: true,
            exclude_scripts: false,
            files: IncludeExcludeFilter::default_for_root(project_root),
        }
    }
}

/// The resolved `[tool.basedpython.build]` options.
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub struct BuildSettings {
    pub(super) files: IncludeExcludeFilter,
    pub(super) sources: bool,
}

impl BuildSettings {
    /// Whether this file belongs in the build output.
    ///
    /// The filter is the only thing consulted here: the build walks the module
    /// tree itself, so "is this file part of the project at all" has already been
    /// decided by the time a path reaches this.
    pub(crate) fn is_file_included(&self, path: &SystemPath) -> bool {
        matches!(
            self.files
                .is_file_included(path, GlobFilterCheckMode::Adhoc),
            IncludeResult::Included { .. }
        )
    }

    /// Whether the build walk should descend into this directory.
    pub fn is_directory_included(&self, path: &SystemPath) -> bool {
        !matches!(
            self.files
                .is_directory_maybe_included(path, GlobFilterCheckMode::Adhoc),
            IncludeResult::Excluded
        )
    }

    /// Whether the output carries the `.by` sources alongside their transpiled python.
    pub fn sources(&self) -> bool {
        self.sources
    }
}

impl BuildSettings {
    pub(crate) fn default(project_root: &SystemPath) -> Self {
        Self {
            files: IncludeExcludeFilter::default_for_root(project_root),
            sources: true,
        }
    }
}

/// A single configuration override that applies to files matching specific patterns.
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub struct Override {
    /// File pattern filter to determine which files this override applies to.
    pub(super) files: IncludeExcludeFilter,

    /// The raw options as specified in the configuration (minus `include` and `exclude`.
    /// Necessary to merge multiple overrides if necessary.
    pub(super) options: Arc<InnerOverrideOptions>,

    /// Pre-resolved rule selection for this override alone.
    /// Used for efficient lookup when only this override matches a file.
    pub(super) settings: Arc<OverrideSettings>,
}

impl Override {
    /// Returns whether this override applies to the given file path.
    fn matches_file(&self, path: &SystemPath) -> bool {
        use crate::glob::{GlobFilterCheckMode, IncludeResult};

        matches!(
            self.files
                .is_file_included(path, GlobFilterCheckMode::Adhoc),
            IncludeResult::Included { .. }
        )
    }
}

/// Resolves the settings for a given file.
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
pub(crate) fn file_settings(db: &dyn Db, file: File) -> FileSettings {
    if let Some(options) = inline_script_options(db, file)
        && crate::is_project_file(db, file)
    {
        return FileSettings::File(Arc::new(OverrideSettings::from_script_options(db, options)));
    }

    let project = db.project();

    let settings = project.settings(db);

    let path = match file.path(db) {
        ruff_db::files::FilePath::System(path) => path,
        ruff_db::files::FilePath::SystemVirtual(_) | ruff_db::files::FilePath::Vendored(_) => {
            return FileSettings::Global;
        }
    };

    let mut matching_overrides = settings
        .overrides()
        .iter()
        .filter(|over| over.matches_file(path));

    let Some(first) = matching_overrides.next() else {
        // If the file matches no override, it uses the global settings.
        return FileSettings::Global;
    };

    let Some(second) = matching_overrides.next() else {
        tracing::debug!("Applying override for file `{path}`: {}", first.files);
        // If the file matches only one override, return that override's settings.
        return FileSettings::File(Arc::clone(&first.settings));
    };

    let mut filters = tracing::enabled!(tracing::Level::DEBUG)
        .then(|| format!("({}), ({})", first.files, second.files));

    let mut overrides = vec![Arc::clone(&first.options), Arc::clone(&second.options)];

    for over in matching_overrides {
        use std::fmt::Write;

        if let Some(filters) = &mut filters {
            let _ = write!(filters, ", ({})", over.files);
        }

        overrides.push(Arc::clone(&over.options));
    }

    if let Some(filters) = &filters {
        tracing::debug!("Applying multiple overrides for file `{path}`: {filters}");
    }

    merge_overrides(db, overrides, ())
}

/// Merges multiple override options, caching the result.
///
/// Overrides often apply to multiple files. This query ensures that we avoid
/// resolving the same override combinations multiple times.
///
/// ## What's up with the `()` argument?
///
/// This is to make Salsa happy because it requires that queries with only a single argument
/// take a salsa-struct as argument, which isn't the case here. The `()` enables salsa's
/// automatic interning for the arguments.
#[salsa::tracked(returns(clone), heap_size=ruff_memory_usage::heap_size)]
fn merge_overrides(db: &dyn Db, overrides: Vec<Arc<InnerOverrideOptions>>, _: ()) -> FileSettings {
    let mut overrides = overrides.into_iter().rev();
    let mut merged = overrides.next().map_or(
        InnerOverrideOptions {
            rules: None,
            analysis: None,
        },
        |first| (*first).clone(),
    );

    for option in overrides {
        merged.combine_with((*option).clone());
    }

    let metadata = db.project().metadata(db);
    let layers = || {
        metadata.options_in_precedence_order(
            metadata.options(),
            metadata.uv_workspace_options.as_deref(),
        )
    };

    // Merge with the project level options by replaying the individual options
    // in the correct precedence order.
    for options in layers() {
        merged.rules.combine_with(options.rules.clone());
        merged.analysis.combine_with(options.analysis.clone());
    }

    if merged.rules.is_none() && merged.analysis.is_none() {
        return FileSettings::Global;
    }

    let rules = merged.rules.unwrap_or_default();
    let analysis = merged.analysis.unwrap_or_default();

    // an override varies `rules` and `analysis`, never the preset those start from. the
    // diagnostics are reported where the project validates its rules and overrides on their own
    let defaults = SettingsDefaults::from_layers(layers());
    let rules = rules.to_rule_selection(db, defaults, &mut Vec::new());
    let analysis = analysis.to_settings(
        db,
        defaults,
        AnalysisOptionsContext::Override,
        &mut Vec::new(),
    );

    FileSettings::File(Arc::new(OverrideSettings { rules, analysis }))
}

/// The resolved settings for a file.
#[derive(Debug, Eq, PartialEq, Clone, get_size2::GetSize)]
pub(crate) enum FileSettings {
    /// The file uses the global settings.
    Global,

    /// The file has specific override settings.
    File(Arc<OverrideSettings>),
}

impl FileSettings {
    pub(crate) fn rules<'a>(&'a self, db: &'a dyn Db) -> &'a RuleSelection {
        match self {
            FileSettings::Global => db.project().settings(db).rules(),
            FileSettings::File(override_settings) => &override_settings.rules,
        }
    }

    pub(crate) fn analysis<'a>(&'a self, db: &'a dyn Db) -> &'a AnalysisSettings {
        match self {
            FileSettings::Global => db.project().settings(db).analysis(),
            FileSettings::File(override_settings) => &override_settings.analysis,
        }
    }
}

#[derive(Debug, Eq, PartialEq, Clone, get_size2::GetSize)]
pub struct OverrideSettings {
    pub(super) rules: RuleSelection,
    pub(super) analysis: AnalysisSettings,
}

impl OverrideSettings {
    /// Resolves rules and analysis settings using the script's inline `[tool.basedpython]` and
    /// `[tool.ty]` tables in place of the project configuration. In descending order of
    /// precedence, the layers are CLI or LSP options, the inline tables, user configuration, and
    /// fallback options. The preset the rules and analysis start from comes from the same layers.
    fn from_script_options(db: &dyn Db, options: &Options) -> Self {
        let metadata = db.project().metadata(db);
        let layers = || metadata.options_in_precedence_order(options, None);

        let mut rules = None;
        let mut analysis = None;
        for layer in layers() {
            rules.combine_with(layer.rules.clone());
            analysis.combine_with(layer.analysis.clone());
        }

        // Script resolution reports the diagnostics, as `file_settings` can't.
        let defaults = SettingsDefaults::from_layers(layers());
        let rules = rules
            .unwrap_or_default()
            .to_rule_selection(db, defaults, &mut Vec::new());
        let mut diagnostics = Vec::new();
        let analysis = analysis.unwrap_or_default().to_settings(
            db,
            defaults,
            AnalysisOptionsContext::TopLevel,
            &mut diagnostics,
        );
        // Editor features use the preset's analysis settings.
        let analysis = if diagnostics.is_empty() {
            analysis
        } else {
            AnalysisSettings {
                compatibility: defaults.compatibility,
                ..AnalysisSettings::from_preset(defaults.preset)
            }
        };
        Self { rules, analysis }
    }
}
