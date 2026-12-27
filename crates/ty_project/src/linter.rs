//! how `by lint` and `by format` are configured: by the project `by check` finds, where
//! basedpython's configuration, a `basedpython.toml` or a `[tool.basedpython]`, configures it, and
//! as ruff is configured everywhere else
//!
//! one configuration is for the whole project. what differs between its directories is set in an
//! override, and a configuration of ruff's in it is ignored. a directory in it with a configuration
//! of basedpython's own is another project

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use anyhow::{Context, Result};
use ruff_db::system::{System, SystemPath, SystemPathBuf};
use ruff_linter::settings::types::OutputFormat;
use ruff_python_ast::PySourceType;
use ruff_python_ast::script::ScriptTag;
use ruff_ranged_value::ValueSource;
use ruff_workspace::configuration::Configuration;
use ruff_workspace::files::{ConfigurationFiles, HostFiles};
use ruff_workspace::options::Options as RuffOptions;
use ruff_workspace::pyproject::{find_fallback_target_version_in, user_settings_toml_in};
use ruff_workspace::resolver::{
    ConfigurationTransformer, FileFilter, Override, Project, ProjectScope, Visited,
};

use rustc_hash::FxHashSet;
use ty_python_core::program::FallibleStrategy;

use crate::GlobFilterCheckMode;
use crate::build_output::BUILD_MANIFEST;
use crate::glob::{IncludeExcludeFilter, IncludeResult};
use crate::metadata::ProjectMetadata;
use crate::metadata::configuration_file::ConfigurationFile;
use crate::metadata::options::{self, LinterOptions, Options};
use crate::metadata::pyproject::{ConfigurationNames, OptionsTable, PyProject};

/// what looking for basedpython's configuration of a file's linter found
#[derive(Debug)]
pub enum LinterConfiguration {
    /// basedpython's configuration configures the project
    Basedpython(Box<ProjectMetadata>),
    /// nothing configures the project, and its user has a configuration of basedpython's. a
    /// directory below it may still be configured
    User(Box<ProjectMetadata>),
    /// ruff's configuration applies, or its defaults
    Ruff,
}

impl LinterConfiguration {
    /// the configuration of the linter for a file in `directory`, on `system`, whose files are
    /// `files`
    pub fn discover(
        directory: &SystemPath,
        system: &dyn System,
        files: &dyn ConfigurationFiles,
    ) -> Result<Self> {
        if let Some(root) = linting_project(directory, system, files) {
            let metadata = Self::metadata_in(root, system)?;
            // where ruff is asked for the directory's configuration, it finds the closest
            for ancestor in directory
                .ancestors()
                .take_while(|ancestor| ancestor.starts_with(root))
            {
                warn_of_ignored(ancestor.as_std_path(), root, files);
            }
            return Ok(Self::Basedpython(Box::new(metadata)));
        }

        if directory
            .ancestors()
            .any(|ancestor| ruffs_configuration(ancestor.as_std_path(), files).is_some())
        {
            return Ok(Self::Ruff);
        }

        let Some(user) = ConfigurationFile::user(system, ConfigurationNames::Basedpython)? else {
            return Ok(Self::Ruff);
        };
        if !user.is_basedpythons() {
            return Ok(Self::Ruff);
        }
        if let Some(ignored) = system
            .user_config_directory()
            .and_then(|directory| user_settings_toml_in(files, directory.as_std_path()))
        {
            tracing::warn!(
                "Ignoring ruff's configuration in `{}` because `{}` takes precedence.",
                ignored.display(),
                user.path()
            );
        }
        let root = directory
            .ancestors()
            .find(|ancestor| system.is_file(&ancestor.join("pyproject.toml")))
            .unwrap_or(directory);
        let mut metadata =
            ProjectMetadata::new(root.file_name().unwrap_or("root"), root.to_path_buf());
        metadata.apply_configuration_files(system)?;
        Ok(Self::User(Box::new(metadata)))
    }

    /// the project basedpython's configuration in `directory` itself configures
    pub fn in_directory(
        directory: &SystemPath,
        system: &dyn System,
    ) -> Result<Option<Box<ProjectMetadata>>> {
        if names_in(directory, system) != Some(ConfigurationNames::Basedpython) {
            return Ok(None);
        }
        Self::metadata_in(directory, system).map(|metadata| Some(Box::new(metadata)))
    }

    /// whether `directory` has a configuration of ruff's that is ignored for basedpython's in a
    /// directory above it, which is warned about
    pub fn ignores_ruffs(
        directory: &SystemPath,
        system: &dyn System,
        files: &dyn ConfigurationFiles,
    ) -> bool {
        if ruffs_configuration(directory.as_std_path(), files).is_none() {
            return false;
        }
        let Some(root) = linting_project(directory, system, files) else {
            return false;
        };
        warn_of_ignored(directory.as_std_path(), root, files);
        true
    }

    fn metadata_in(root: &SystemPath, system: &dyn System) -> Result<ProjectMetadata> {
        let mut metadata = ProjectMetadata::discover(root, system)?;
        metadata.apply_configuration_files(system)?;
        Ok(metadata)
    }

    /// the configuration in the file at `path`, named by the user, whose paths resolve against
    /// `root`
    pub fn from_file(path: &SystemPath, root: &SystemPath, system: &dyn System) -> Result<Self> {
        let mut metadata = match path.file_name() {
            Some("basedpython.toml") => {
                ProjectMetadata::from_config_file(path.to_path_buf(), root, system)?
            }
            Some("pyproject.toml") => {
                let content = system
                    .read_to_string(path)
                    .with_context(|| format!("Failed to read `{path}`"))?;
                if !has_tool_table(&content, OptionsTable::Basedpython.key()) {
                    return Ok(Self::Ruff);
                }
                let pyproject = PyProject::from_toml_str(
                    &content,
                    ValueSource::File(Arc::new(path.to_path_buf())),
                    ConfigurationNames::Basedpython,
                )
                .with_context(|| format!("Failed to parse `{path}`"))?;
                ProjectMetadata::from_options(
                    pyproject.options().cloned().unwrap_or_default(),
                    root.to_path_buf(),
                    pyproject.project.as_ref(),
                    &FallibleStrategy,
                )?
            }
            _ => return Ok(Self::Ruff),
        };
        metadata.apply_configuration_files(system)?;
        Ok(Self::Basedpython(Box::new(metadata)))
    }
}

/// the closest directory above `directory`, itself included, whose configuration of basedpython's
/// configures its linter. a project between them that is configured for ty and ruff is linted as
/// ruff does it
fn linting_project<'a>(
    directory: &'a SystemPath,
    system: &dyn System,
    files: &dyn ConfigurationFiles,
) -> Option<&'a SystemPath> {
    let mut is_configured_for_ruff = false;
    for ancestor in directory.ancestors() {
        is_configured_for_ruff |= ruffs_configuration(ancestor.as_std_path(), files).is_some();
        match names_in(ancestor, system) {
            Some(ConfigurationNames::Basedpython) => return Some(ancestor),
            Some(ConfigurationNames::Ty) if is_configured_for_ruff => return None,
            Some(ConfigurationNames::Ty) | None => {}
        }
    }
    None
}

/// whose configuration `directory` is configured by, `None` for one with neither. a
/// `pyproject.toml` that is no toml configures nothing here: whoever reads the configuration that
/// is found reports it
fn names_in(directory: &SystemPath, system: &dyn System) -> Option<ConfigurationNames> {
    if system.is_file(&directory.join("basedpython.toml")) {
        return Some(ConfigurationNames::Basedpython);
    }
    let pyproject = system
        .read_to_string(&directory.join("pyproject.toml"))
        .unwrap_or_default();
    if has_tool_table(&pyproject, OptionsTable::Basedpython.key()) {
        Some(ConfigurationNames::Basedpython)
    } else if system.is_file(&directory.join("ty.toml"))
        || has_tool_table(&pyproject, OptionsTable::Ty.key())
    {
        Some(ConfigurationNames::Ty)
    } else {
        None
    }
}

/// the file of `directory` ruff would be configured by. it is not read further than to tell that,
/// so one with a mistake in it is a configuration too
fn ruffs_configuration(directory: &Path, files: &dyn ConfigurationFiles) -> Option<PathBuf> {
    [".ruff.toml", "ruff.toml", "pyproject.toml"]
        .into_iter()
        .map(|name| directory.join(name))
        .find(|path| {
            files.is_file(path)
                && (!path.ends_with("pyproject.toml")
                    || files
                        .read_to_string(path)
                        .is_ok_and(|content| has_tool_table(&content, "ruff")))
        })
}

/// warns where ruff's configuration in `directory` is ignored, for basedpython's in `root`, once
/// for each: a command comes by a directory more than once
fn warn_of_ignored(directory: &Path, root: &SystemPath, files: &dyn ConfigurationFiles) {
    static WARNED: LazyLock<Mutex<FxHashSet<PathBuf>>> = LazyLock::new(Mutex::default);

    if let Some(ignored) = ruffs_configuration(directory, files)
        && WARNED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(ignored.clone())
    {
        tracing::warn!(
            "Ignoring ruff's configuration in `{}` because basedpython's in `{root}` takes \
            precedence.",
            ignored.display()
        );
    }
}

/// whether the `pyproject.toml` with the content `pyproject` has a `[tool]` table of `name`
fn has_tool_table(pyproject: &str, name: &str) -> bool {
    toml::de::DeTable::parse(pyproject).is_ok_and(|root| {
        root.get_ref()
            .get("tool")
            .and_then(|tool| tool.get_ref().as_table())
            .is_some_and(|tool| tool.contains_key(name))
    })
}

/// the directories a project's modules are imported from, which decide how its imports are sorted,
/// where its layout decides them: no configuration file changes when one is added
#[derive(Debug)]
pub struct LayoutRoots {
    root: SystemPathBuf,
    project_name: String,
    found: Vec<SystemPathBuf>,
}

impl LayoutRoots {
    /// whether the layout of the project is what it was
    pub fn is_current(&self, system: &dyn System) -> bool {
        Options::default().first_party_roots(&self.root, &self.project_name, system) == self.found
    }
}

impl ProjectMetadata {
    /// the directories the project's layout has its modules in, `None` where it configures them
    pub fn layout_roots(&self, system: &dyn System) -> Option<LayoutRoots> {
        let merged = self.to_merged_options();
        let options = merged.options();
        let is_configured = options
            .environment
            .as_ref()
            .is_some_and(|environment| environment.root.is_some());
        (!is_configured).then(|| LayoutRoots {
            root: self.root().to_path_buf(),
            project_name: self.name().to_string(),
            found: options.first_party_roots(self.root(), self.name(), system),
        })
    }

    /// what an editor sets of `by lint` and `by format` for the project, and its python version.
    /// the editor's overrides are left out. `None` where it sets none of these
    pub fn editors_linter_configuration(
        &self,
        files: &dyn ConfigurationFiles,
    ) -> Result<Option<Configuration>> {
        let target_version = self
            .override_options()
            .and_then(|options| options.environment.as_ref())
            .and_then(|environment| environment.python_version.as_ref())
            .map(|version| (**version).into());
        let configuration = self
            .editors_linter_options()
            .map(|options| {
                Configuration::from_options_in(
                    files,
                    options.into_ruff(),
                    None,
                    self.root().as_std_path(),
                )
            })
            .transpose()?;
        if configuration.is_none() && target_version.is_none() {
            return Ok(None);
        }
        Ok(Some(Configuration {
            target_version,
            ..configuration.unwrap_or_default()
        }))
    }

    /// this project as the linter and the formatter read it, `transformer` applied to its
    /// settings
    pub fn to_linter_project(
        &self,
        system: &dyn System,
        files: &dyn ConfigurationFiles,
        transformer: &dyn ConfigurationTransformer,
    ) -> Result<Project> {
        let root = self.root();
        let merged = self.to_merged_options();
        let merged = merged.options();
        let config_path = self
            .configuration_location()
            .map(|location| location.path().to_path_buf())
            .or_else(|| self.user_configuration_path().map(SystemPath::to_path_buf));

        let mut configuration = Configuration {
            // `src` chooses the files, so ruff's own exclusions exclude none
            exclude: Some(Vec::new()),
            src: Some(
                merged
                    .first_party_roots(root, self.name(), system)
                    .into_iter()
                    .map(SystemPathBuf::into_std_path_buf)
                    .collect(),
            ),
            respect_gitignore: merged.src.as_ref().and_then(|src| src.respect_ignore_files),
            target_version: merged
                .environment
                .as_ref()
                .and_then(|environment| environment.python_version.as_ref())
                .map(|version| (**version).into())
                .or_else(|| {
                    find_fallback_target_version_in(files, root.as_std_path()).map(Into::into)
                }),
            output_format: merged
                .terminal
                .as_ref()
                .and_then(|terminal| terminal.output_format.as_ref())
                .map(|format| output_format(**format)),
            ..Configuration::default()
        };

        let to_configuration = |options: LinterOptions| {
            Configuration::from_options_in(
                files,
                options.into_ruff(),
                config_path.as_deref().map(SystemPath::as_std_path),
                root.as_std_path(),
            )
        };
        // a layer is combined as ruff combines a configuration with the one it extends, so an
        // `extend-select` adds to what the layer below selects
        for layer in self.linter_layers() {
            configuration = configuration.combine(to_configuration(layer.linter_options())?);
        }

        let mut overrides = Vec::new();
        let mut overrides_text = String::new();
        for section in merged
            .overrides
            .iter()
            .flat_map(|overrides| overrides.iter())
        {
            let Some((filter, options)) = section.linter_options(root, system)? else {
                continue;
            };
            let _ = write!(overrides_text, "{filter:?} {options:?}");
            let set = to_configuration(options)?;
            // a mistake is reported whether or not a file is linted that the override is for
            transformer
                .transform(set.clone().combine(configuration.clone()))
                .into_settings(root.as_std_path())
                .context("Invalid settings in an override")?;
            overrides.push(Override {
                files: Box::new(OverrideFiles(filter)),
                configuration: set,
            });
        }

        if !overrides.is_empty() {
            // what is set over the overrides decides the results with them too
            let set = transformer.transform(Configuration::default());
            let _ = write!(overrides_text, " {set:?}");
        }

        let scope = ProjectScope {
            files: Some(Box::new(ProjectFiles {
                filter: merged.source_filter(root, system)?,
                root: root.to_path_buf(),
                exclude_scripts: merged
                    .src
                    .as_ref()
                    .and_then(|src| src.exclude_scripts.as_ref())
                    .is_some_and(|exclude| **exclude),
                on_host: files.is_host(),
            })),
            overrides_text: (!overrides.is_empty()).then_some(overrides_text),
            overrides,
        };
        Ok(
            Project::resolve(configuration, root.as_std_path(), transformer)?
                .with_scope(scope, config_path.map(SystemPathBuf::into_std_path_buf)),
        )
    }
}

impl LinterOptions {
    fn into_ruff(self) -> RuffOptions {
        RuffOptions {
            line_length: self.line_length.map(LinterOption::into_inner),
            indent_width: self.indent_width.map(LinterOption::into_inner),
            lint: self.lint.map(LinterOption::into_inner),
            format: self.format.map(LinterOption::into_inner),
            ..RuffOptions::default()
        }
    }
}

fn output_format(format: options::OutputFormat) -> OutputFormat {
    match format {
        options::OutputFormat::Full => OutputFormat::Full,
        options::OutputFormat::Concise => OutputFormat::Concise,
        options::OutputFormat::Gitlab => OutputFormat::Gitlab,
        options::OutputFormat::Github => OutputFormat::Github,
        #[cfg(feature = "junit")]
        options::OutputFormat::Junit => OutputFormat::Junit,
        options::OutputFormat::Sarif => OutputFormat::Sarif,
    }
}

/// the files of a project, as `by check` chooses them
#[derive(Debug)]
struct ProjectFiles {
    filter: IncludeExcludeFilter,
    root: SystemPathBuf,
    /// whether to leave out scripts, `src.exclude-scripts`
    exclude_scripts: bool,
    /// whether the paths are the host's, where what a build wrote is found, and what a script is
    on_host: bool,
}

impl ProjectFiles {
    fn is_build_output(&self, directory: &SystemPath) -> bool {
        self.on_host
            && directory != &*self.root
            && HostFiles.is_file(directory.join(BUILD_MANIFEST).as_std_path())
    }

    /// whether the file at `path` is a script the project leaves out
    fn is_excluded_script(&self, path: &SystemPath) -> bool {
        self.exclude_scripts
            && self.on_host
            && HostFiles
                .read_to_string(path.as_std_path())
                .is_ok_and(|source| ScriptTag::parse(&source).is_some())
    }

    fn includes_file(&self, path: &SystemPath, mode: GlobFilterCheckMode) -> bool {
        match self.filter.is_file_included(path, mode) {
            IncludeResult::Included { .. } => !self.is_excluded_script(path),
            // `src.include` chooses modules. the rules about a `pyproject.toml` are about the
            // project's own
            IncludeResult::NotIncluded => {
                path.file_name() == Some("pyproject.toml") && path.parent() == Some(&*self.root)
            }
            IncludeResult::Excluded => false,
        }
    }
}

impl FileFilter for ProjectFiles {
    fn includes(&self, path: &Path, visited: Visited) -> bool {
        // a path that is not unicode is one ty can't check, and that no pattern can match
        let Some(path) = SystemPath::from_std_path(path) else {
            return false;
        };
        match visited {
            Visited::Directory => {
                !self.is_build_output(path)
                    && matches!(
                        self.filter
                            .is_directory_maybe_included(path, GlobFilterCheckMode::TopDown),
                        IncludeResult::Included { .. }
                    )
            }
            Visited::File => self.includes_file(path, GlobFilterCheckMode::TopDown),
            Visited::Alone => {
                self.includes_file(path, GlobFilterCheckMode::Adhoc)
                    && !path
                        .ancestors()
                        .skip(1)
                        .take_while(|directory| directory.starts_with(&self.root))
                        .any(|directory| self.is_build_output(directory))
            }
        }
    }

    /// as `by check` has it: by its extension, or by being named in `src.include`
    fn is_python(&self, path: &Path) -> bool {
        SystemPath::from_std_path(path).is_some_and(|path| {
            match self
                .filter
                .is_file_included(path, GlobFilterCheckMode::TopDown)
            {
                IncludeResult::Included { literal_match } => {
                    literal_match == Some(true)
                        || path
                            .extension()
                            .and_then(PySourceType::try_from_extension)
                            .is_some()
                }
                IncludeResult::Excluded | IncludeResult::NotIncluded => false,
            }
        })
    }
}

/// the files an override is for
#[derive(Debug)]
struct OverrideFiles(IncludeExcludeFilter);

impl FileFilter for OverrideFiles {
    fn includes(&self, path: &Path, _: Visited) -> bool {
        SystemPath::from_std_path(path).is_some_and(|path| {
            matches!(
                self.0.is_file_included(path, GlobFilterCheckMode::Adhoc),
                IncludeResult::Included { .. }
            )
        })
    }
}

/// whether `options`, read from a configuration of ty's, set something of the linter's, which only
/// basedpython's configuration does
pub(crate) fn warn_of_unread_linter_options(options: &Options, source: &str) {
    if options.configures_linter() {
        tracing::warn!(
            "The settings for `by lint` and `by format` in {source} are not read: ty's \
            configuration has none. Set them in `[tool.basedpython]` or a `basedpython.toml`."
        );
    }
}

/// an option of ruff's in basedpython's configuration. where layers of configuration are merged,
/// it is the highest layer's: [`ProjectMetadata::to_linter_project`] combines the layers as ruff
/// does
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct LinterOption<T>(T);

impl<T> LinterOption<T> {
    fn into_inner(self) -> T {
        self.0
    }
}

impl<T> ty_combine::Combine for LinterOption<T> {
    fn combine_with(&mut self, _other: Self) {}
}

impl<T> get_size2::GetSize for LinterOption<T> {}

#[cfg(feature = "schemars")]
impl<T: schemars::JsonSchema> schemars::JsonSchema for LinterOption<T> {
    fn inline_schema() -> bool {
        T::inline_schema()
    }

    fn schema_name() -> std::borrow::Cow<'static, str> {
        T::schema_name()
    }

    fn schema_id() -> std::borrow::Cow<'static, str> {
        T::schema_id()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        T::json_schema(generator)
    }
}
