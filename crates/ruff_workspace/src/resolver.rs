//! Discover Python files, and their corresponding [`Settings`], from the
//! filesystem.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result};
use anyhow::{anyhow, bail};
use globset::{Candidate, GlobSet};
use ignore::{DirEntry, Error, ParallelVisitor, WalkBuilder, WalkState};
use itertools::Itertools;
use log::debug;
use matchit::{InsertError, Router};
use path_absolutize::path_dedot;
use path_slash::PathExt;
use rustc_hash::{FxHashMap, FxHashSet};

use ruff_linter::fs;
use ruff_linter::package::PackageRoot;
use ruff_linter::packaging::{PackageLookups, is_package};
use ruff_linter::settings::LinterSettings;

use crate::configuration::Configuration;
use crate::files::{ConfigurationFiles, HostFiles};
use crate::pyproject::settings_toml;
use crate::settings::Settings;
use crate::{FileResolverSettings, pyproject};

/// The root project and configuration discovery strategy for a Ruff invocation.
///
/// The root settings come from a selected configuration file, user-level configuration, or
/// Ruff's defaults. With hierarchical discovery, a closer configuration can supply the settings
/// for an individual input. For example, `ruff check .` uses `tests/ruff.toml` for files under
/// `tests/` if it exists. With `--config <path>` or `--isolated`, the root settings apply to every
/// input instead.
#[derive(Debug)]
pub struct RootProject {
    /// Whether to look for a closer configuration file for each input.
    pub strategy: PyprojectDiscoveryStrategy,
    /// The invocation's root configuration and its resolved settings.
    pub project: Project,
}

/// How the resolver chooses a configuration for each input file.
#[derive(Debug, Copy, Clone)]
pub enum PyprojectDiscoveryStrategy {
    /// Use the root settings for every file, as with `--config <path>` or `--isolated`.
    Fixed,
    /// Use the closest configuration in the file's directory or its ancestors,
    /// falling back to the root settings.
    Hierarchical,
}

impl PyprojectDiscoveryStrategy {
    #[inline]
    const fn is_hierarchical(self) -> bool {
        matches!(self, PyprojectDiscoveryStrategy::Hierarchical)
    }
}

#[derive(Debug)]
pub struct Resolver<'a> {
    root_project: &'a RootProject,
    /// Projects discovered beneath the root project.
    projects: Vec<Project>,
    /// A router from path to index into the `projects` vector.
    router: Router<usize>,
    /// A project with each set of its overrides that applies to a file: by its index in
    /// `projects`, `None` for the root project, and the overrides' indices.
    overridden: FxHashMap<(Option<usize>, Box<[usize]>), Project>,
}

impl<'a> Resolver<'a> {
    /// Create a new [`Resolver`] for the given [`RootProject`].
    pub fn new(root_project: &'a RootProject) -> Self {
        Self {
            root_project,
            projects: Vec::new(),
            router: Router::new(),
            overridden: FxHashMap::default(),
        }
    }

    /// the project of the file at `path`, read from standard input: the root project, with the
    /// overrides for the file
    pub fn project_of_stdin(
        &mut self,
        path: Option<&Path>,
        transformer: &dyn ConfigurationTransformer,
    ) -> Result<&Project> {
        let Some(path) = path else {
            return Ok(&self.root_project.project);
        };
        let path = fs::normalize_path(path);
        let root = &self.root_project.project;
        let applied = root.overrides_of(&path);
        if applied.is_empty() {
            return Ok(root);
        }
        let project = root.with_overrides(&applied, transformer)?;
        Ok(self.overridden.entry((None, applied)).or_insert(project))
    }

    /// resolve the projects of `files` with the overrides for each file, for
    /// [`Self::resolve_with_path`] to answer
    fn apply_all_overrides<'p>(
        &mut self,
        files: impl Iterator<Item = &'p Path>,
        transformer: &dyn ConfigurationTransformer,
    ) -> Result<()> {
        for path in files {
            let (index, project) = self.project_at(path);
            let applied = project.overrides_of(path);
            if applied.is_empty() || self.overridden.contains_key(&(index, applied.clone())) {
                continue;
            }
            let project = project.with_overrides(&applied, transformer)?;
            self.overridden.insert((index, applied), project);
        }
        Ok(())
    }

    /// the project of `path` before its overrides, and its index in `projects`, `None` for the
    /// root project
    fn project_at(&self, path: &Path) -> (Option<usize>, &Project) {
        if self.is_hierarchical()
            && let Ok(found) = self.router.at(path.to_slash_lossy().as_ref())
        {
            return (Some(*found.value), &self.projects[*found.value]);
        }
        (None, &self.root_project.project)
    }

    /// whether the choice of files of the project of `path` leaves it out
    fn is_out_of_scope(&self, path: &Path, visited: Visited) -> bool {
        self.project_at(path).1.leaves_out(path, visited)
    }

    /// Return the [`Settings`] from the [`RootProject`].
    #[inline]
    pub fn root_settings(&self) -> &Settings {
        &self.root_project.project.settings
    }

    /// Return `true` if the [`Resolver`] is using a hierarchical discovery strategy.
    #[inline]
    fn is_hierarchical(&self) -> bool {
        self.root_project.strategy.is_hierarchical()
    }

    /// Return `true` if the [`Resolver`] should force-exclude files passed directly to the CLI.
    #[inline]
    pub fn force_exclude(&self) -> bool {
        self.root_settings().file_resolver.force_exclude
    }

    /// Return `true` if the [`Resolver`] should respect `.gitignore` files.
    #[inline]
    fn respect_gitignore(&self) -> bool {
        self.root_settings().file_resolver.respect_gitignore
    }

    /// Add resolved [`Settings`] under the given directory.
    fn add(&mut self, path: &Path, settings: Project) {
        self.projects.push(settings);

        // Normalize the path to use `/` separators and escape the '{' and '}' characters,
        // which matchit uses for routing parameters.
        let path = path.to_slash_lossy().replace('{', "{{").replace('}', "}}");

        match self
            .router
            .insert(format!("{path}/{{*filepath}}"), self.projects.len() - 1)
        {
            Ok(()) => {}
            Err(InsertError::Conflict { .. }) => {
                return;
            }
            Err(_) => unreachable!("file paths are escaped before being inserted in the router"),
        }

        // Insert a mapping that matches the directory itself (without a trailing slash).
        // Inserting should always succeed because conflicts are resolved above and the above insertion guarantees
        // that the path is correctly escaped.
        self.router.insert(path, self.projects.len() - 1).unwrap();
    }

    /// Return the appropriate [`Settings`] for a given [`Path`].
    pub fn resolve(&self, path: &Path) -> &Settings {
        &self.resolve_with_path(path).settings
    }

    /// Return the appropriate [`Settings`] and config file path for a given [`Path`].
    pub fn resolve_with_path(&self, path: &Path) -> &Project {
        let (index, project) = self.project_at(path);
        if self.overridden.is_empty() {
            return project;
        }
        self.overridden
            .get(&(index, project.overrides_of(path)))
            .unwrap_or(project)
    }

    /// Return a mapping from Python package to its package root.
    pub fn package_roots(
        &'a self,
        files: &[&'a Path],
    ) -> FxHashMap<&'a Path, Option<PackageRoot<'a>>> {
        // Pre-populate the module cache, since the list of files could (but isn't
        // required to) contain some `__init__.py` files.
        let mut package_cache: FxHashMap<&Path, bool> = FxHashMap::default();
        for file in files {
            if matches!(
                file.file_name().and_then(|n| n.to_str()),
                Some("__init__.py" | "__init__.pyi" | "__init__.by" | "__init__.byi")
            ) && let Some(parent) = file.parent()
            {
                package_cache.insert(parent, true);
            }
        }

        // Search for the package root for each file.
        let lookups = PackageLookups::default();
        let mut package_roots: FxHashMap<&Path, Option<PackageRoot<'_>>> = FxHashMap::default();
        for file in files {
            if let Some(package) = file.parent() {
                package_roots.entry(package).or_insert_with(|| {
                    detect_package_root_with_cache(
                        package,
                        &self.resolve(file).linter,
                        &mut package_cache,
                        &lookups,
                    )
                    .map(|path| PackageRoot::Root { path })
                });
            }
        }

        // Discard any nested roots.
        //
        // For example, if `./foo/__init__.py` is a root, and then `./foo/bar` is empty, and
        // `./foo/bar/baz/__init__.py` was detected as a root, we should only consider
        // `./foo/__init__.py`.
        let mut router: Router<&Path> = Router::new();
        for root in package_roots
            .values()
            .flatten()
            .copied()
            .map(PackageRoot::path)
            .collect::<BTreeSet<_>>()
        {
            // Normalize the path to use `/` separators and escape the '{' and '}' characters,
            // which matchit uses for routing parameters.
            let path = root.to_slash_lossy().replace('{', "{{").replace('}', "}}");
            if let Ok(matched) = router.at_mut(&path) {
                debug!(
                    "Ignoring nested package root: {} (under {})",
                    root.display(),
                    matched.value.display()
                );
                package_roots.insert(root, Some(PackageRoot::nested(root)));
            } else {
                let _ = router.insert(format!("{path}/{{*filepath}}"), root);
            }
        }

        package_roots
    }

    /// Return an iterator over the resolved [`Settings`] in this [`Resolver`].
    pub fn settings(&self) -> impl Iterator<Item = &Settings> + Clone {
        std::iter::once(self.root_settings())
            .chain(self.projects.iter().map(|entry| &entry.settings))
            .chain(self.overridden.values().map(|entry| &entry.settings))
    }
}

/// how a [`FileFilter`] is asked about a path
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visited {
    /// about a directory a walk found, having asked about each above it
    Directory,
    /// about a file a walk found, having asked about each directory above it
    File,
    /// about a file on its own
    Alone,
}

/// a choice of files made by the configuration of another program than ruff
pub trait FileFilter: std::fmt::Debug + Send + Sync + UnwindSafe + RefUnwindSafe {
    /// whether `path` is one of the files, or a directory that may hold one
    fn includes(&self, path: &Path, visited: Visited) -> bool;

    /// whether the file at `path`, one of the files, is python whatever its name. one that isn't
    /// is linted where ruff's `include` has it
    fn is_python(&self, _path: &Path) -> bool {
        false
    }
}

/// settings for some of a project's files
#[derive(Debug)]
pub struct Override {
    /// the files
    pub files: Box<dyn FileFilter>,
    /// what is set for them, over the project's configuration
    pub configuration: Configuration,
}

/// what the configuration of another program than ruff decides of a project beside its settings.
/// a script's `[tool.ruff]` table does not configure a file of such a project
#[derive(Debug, Default)]
pub struct ProjectScope {
    /// the project's files, among those the settings include. `None` for all of them
    pub files: Option<Box<dyn FileFilter>>,
    /// settings for some of the files, a later one's over an earlier one's
    pub overrides: Vec<Override>,
    /// the overrides as text, which tells results cached with others from this project's
    pub overrides_text: Option<String>,
}

impl ProjectScope {
    /// the indices of the overrides for the file at `path`
    fn overrides_of(&self, path: &Path) -> Box<[usize]> {
        self.overrides
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.files.includes(path, Visited::Alone))
            .map(|(index, _)| index)
            .collect()
    }
}

/// A Ruff project, grouping files that share configuration and a project root.
///
/// A project can use default configuration without a configuration file. With hierarchical
/// discovery, a nested configuration starts another project for files under that directory.
/// The configuration is retained before CLI or editor overrides; the settings include them.
#[derive(Debug)]
pub struct Project {
    /// The merged configuration before CLI or editor overrides are applied.
    pub(super) configuration: Configuration,
    /// The resolved settings, including CLI or editor overrides.
    pub settings: Settings,
    /// Absolute, normalized path to the configuration file, if one was loaded.
    config_path: Option<PathBuf>,
    /// What decides the project's files and overrides, where its configuration isn't ruff's.
    scope: Option<Box<ProjectScope>>,
}

impl Project {
    /// Apply invocation overrides and resolve the project's settings.
    pub fn resolve(
        configuration: Configuration,
        project_root: &Path,
        transformer: &dyn ConfigurationTransformer,
    ) -> Result<Self> {
        let settings = transformer
            .transform(configuration.clone())
            .into_settings(project_root)?;
        Ok(Self {
            configuration,
            settings,
            config_path: None,
            scope: None,
        })
    }

    /// Use the built-in defaults if configuration resolution failed during error recovery.
    pub fn fallback(project_root: &Path) -> Self {
        Self {
            configuration: Configuration::default(),
            settings: Settings::new(project_root),
            config_path: None,
            scope: None,
        }
    }

    /// Record an absolute, normalized configuration path, as `files` spells one.
    fn with_config_path(mut self, path: PathBuf, files: &dyn ConfigurationFiles) -> Self {
        if files.is_host() {
            debug_assert!(path.is_absolute());
            debug_assert_eq!(path.as_os_str(), fs::normalize_path(&path).as_os_str());
        }
        self.config_path = Some(path);
        self
    }

    pub fn config_path(&self) -> Option<&Path> {
        self.config_path.as_deref()
    }

    /// this project, configured by the file at `config_path` of another program than ruff
    #[must_use]
    pub fn with_scope(mut self, scope: ProjectScope, config_path: Option<PathBuf>) -> Self {
        self.settings.overrides.clone_from(&scope.overrides_text);
        self.scope = Some(Box::new(scope));
        self.config_path = config_path;
        self
    }

    /// whether the project's own choice of files leaves `path` out
    pub fn leaves_out(&self, path: &Path, visited: Visited) -> bool {
        self.scope
            .as_deref()
            .and_then(|scope| scope.files.as_deref())
            .is_some_and(|files| !files.includes(path, visited))
    }

    /// whether the project's own choice of files has the file at `path` as python
    fn has_as_python(&self, path: &Path) -> bool {
        self.scope
            .as_deref()
            .and_then(|scope| scope.files.as_deref())
            .is_some_and(|files| files.is_python(path))
    }

    /// the indices of the overrides for the file at `path`
    pub fn overrides_of(&self, path: &Path) -> Box<[usize]> {
        self.scope
            .as_deref()
            .map(|scope| scope.overrides_of(path))
            .unwrap_or_default()
    }

    /// this project with its overrides at the indices `applied`, a later one's settings over an
    /// earlier one's
    pub fn with_overrides(
        &self,
        applied: &[usize],
        transformer: &dyn ConfigurationTransformer,
    ) -> Result<Self> {
        let mut configuration = self.configuration.clone();
        for entry in applied
            .iter()
            .filter_map(|index| self.scope.as_deref()?.overrides.get(*index))
        {
            configuration = entry.configuration.clone().combine(configuration);
        }
        let mut project = Self::resolve(
            configuration,
            &self.settings.file_resolver.project_root,
            transformer,
        )?;
        project
            .settings
            .overrides
            .clone_from(&self.settings.overrides);
        project.config_path.clone_from(&self.config_path);
        // it stays a project of another program's configuration
        project.scope = self.scope.as_ref().map(|_| Box::default());
        Ok(project)
    }

    /// whether the project is configured by another program's configuration than ruff's
    pub(crate) fn has_scope(&self) -> bool {
        self.scope.is_some()
    }
}

/// A wrapper around `detect_package_root` to cache filesystem lookups.
fn detect_package_root_with_cache<'a>(
    path: &'a Path,
    settings: &LinterSettings,
    package_cache: &mut FxHashMap<&'a Path, bool>,
    lookups: &PackageLookups,
) -> Option<&'a Path> {
    let mut current = None;
    for parent in path.ancestors() {
        if !is_package_with_cache(parent, settings, package_cache, lookups) {
            return current;
        }
        current = Some(parent);
    }
    current
}

/// A wrapper around `is_package` to cache filesystem lookups.
fn is_package_with_cache<'a>(
    path: &'a Path,
    settings: &LinterSettings,
    package_cache: &mut FxHashMap<&'a Path, bool>,
    lookups: &PackageLookups,
) -> bool {
    // FIXME: Package membership depends on namespace_packages, but this cache is shared
    // across configurations and keyed only by directory. Fixing the cache alone is not
    // sufficient: the global nested-root pass in Resolver::package_roots can then
    // overwrite roots discovered under other configurations, causing incorrect lint
    // fixes (for example, TID252).
    *package_cache
        .entry(path)
        .or_insert_with(|| is_package(path, settings, lookups))
}

/// what configures a directory, to a program that runs ruff and has its own configuration
#[derive(Debug)]
pub enum DirectoryConfiguration {
    /// the program's own configuration in the directory
    Own(Box<Project>),
    /// nothing in the directory: the program's configuration above it applies, and one of ruff's
    /// in it is ignored
    Above,
    /// ruff's configuration, where the directory has one
    Ruffs,
}

/// Applies a transformation to a [`Configuration`].
///
/// Used to override options with the values provided by the CLI.
pub trait ConfigurationTransformer {
    fn transform(&self, config: Configuration) -> Configuration;

    /// what configures `directory`
    fn configuration_of(&self, _directory: &Path) -> Result<DirectoryConfiguration> {
        Ok(DirectoryConfiguration::Ruffs)
    }
}

/// the project configured in `directory`, by the program running ruff or by ruff's configuration
fn project_in(
    directory: &Path,
    transformer: &dyn ConfigurationTransformer,
    origin: ConfigurationOrigin,
    cache: Option<&ConfigurationCache>,
) -> Result<Option<Project>> {
    match transformer.configuration_of(directory)? {
        DirectoryConfiguration::Own(project) => return Ok(Some(*project)),
        DirectoryConfiguration::Above => return Ok(None),
        DirectoryConfiguration::Ruffs => {}
    }
    settings_toml(directory)?
        .map(|pyproject| {
            resolve_scoped_settings_in(
                &HostFiles,
                &path_dedot::CWD,
                &pyproject,
                transformer,
                origin,
                cache,
            )
        })
        .transpose()
}

/// Configurations shared during one traversal, before inheritance and overrides.
///
/// Paths are already normalized, so the project root is part of the cache key.
/// Target-version fallbacks and CLI overrides remain specific to each chain.
#[derive(Default)]
pub struct ConfigurationCache {
    configurations: RwLock<FxHashMap<(PathBuf, PathBuf), Arc<Configuration>>>,
}

impl ConfigurationCache {
    fn get_or_try_insert_with(
        &self,
        path: &Path,
        project_root: &Path,
        load: impl FnOnce() -> Result<Configuration>,
    ) -> Result<Configuration> {
        let key = (path.to_path_buf(), project_root.to_path_buf());
        let cached = self.configurations.read().unwrap().get(&key).cloned();
        if let Some(configuration) = cached {
            return Ok((*configuration).clone());
        }

        // Parsing, conversion, and cloning stay outside the lock so unrelated
        // configurations can load in parallel.
        let configuration = Arc::new(load()?);
        let shared = self
            .configurations
            .write()
            .unwrap()
            .entry(key)
            .or_insert_with(|| Arc::clone(&configuration))
            .clone();
        Ok((*shared).clone())
    }
}

/// Recursively resolve a [`Configuration`] from a `pyproject.toml` file at the
/// specified [`Path`].
pub fn resolve_configuration(
    initial_config_path: &Path,
    origin: ConfigurationOrigin<'_>,
) -> Result<Configuration> {
    resolve_configuration_with_cache(
        &HostFiles,
        &path_dedot::CWD,
        initial_config_path,
        origin,
        None,
    )
    .map(|(_, configuration)| configuration)
}

fn resolve_configuration_with_cache(
    files: &dyn ConfigurationFiles,
    cwd: &Path,
    initial_config_path: &Path,
    origin: ConfigurationOrigin<'_>,
    configuration_cache: Option<&ConfigurationCache>,
) -> Result<(PathBuf, Configuration)> {
    let mut configurations = indexmap::IndexMap::new();
    let mut next = Some(fs::normalize_path_to(initial_config_path, cwd));
    while let Some(path) = next {
        if configurations.contains_key(&path) {
            bail!(format!(
                "Circular configuration detected: {chain}",
                chain = configurations
                    .keys()
                    .chain([&path])
                    .map(|p| format!("`{}`", p.display()))
                    .join(" extends "),
            ));
        }

        let project_root = origin.project_root(&path, cwd);
        let load = || {
            let options = pyproject::load_options(files, &path).with_context(|| {
                if configurations.is_empty() {
                    format!(
                        "Failed to load configuration `{path}`",
                        path = path.display()
                    )
                } else {
                    let chain = configurations
                        .keys()
                        .chain([&path])
                        .map(|p| format!("`{}`", p.display()))
                        .join(" extends ");
                    format!(
                        "Failed to load extended configuration `{path}` ({chain})",
                        path = path.display()
                    )
                }
            })?;
            Configuration::from_options_in(files, options, Some(&path), project_root)
        };
        let configuration = if let Some(cache) = configuration_cache {
            cache.get_or_try_insert_with(&path, project_root, load)?
        } else {
            load()?
        };

        // If extending, continue to collect.
        next = configuration.extend.as_ref().map(|extend| {
            fs::normalize_path_to(
                extend,
                path.parent()
                    .expect("Expected pyproject.toml file to be in parent directory"),
            )
        });

        // Keep track of (1) the paths we've already resolved (to avoid cycles), and (2)
        // the base configuration for every path.
        configurations.insert(path, configuration);
    }

    // Merge the configurations, in order.
    let mut configurations = configurations.into_iter();
    let (config_path, mut configuration) = configurations.next().unwrap();
    for (_, extend) in configurations {
        configuration = configuration.combine(extend);
    }

    Ok((
        config_path,
        configuration.apply_fallbacks(files, origin, initial_config_path),
    ))
}

/// Resolve settings from a configuration file, reusing configuration files shared by the traversal.
pub fn resolve_scoped_settings(
    pyproject: &Path,
    transformer: &dyn ConfigurationTransformer,
    origin: ConfigurationOrigin<'_>,
    configuration_cache: Option<&ConfigurationCache>,
) -> Result<Project> {
    resolve_scoped_settings_in(
        &HostFiles,
        &path_dedot::CWD,
        pyproject,
        transformer,
        origin,
        configuration_cache,
    )
}

/// the [`Project`] the configuration file `pyproject` of `files` resolves to, as
/// [`resolve_scoped_settings`] resolves it, with `cwd` standing in for the current directory
fn resolve_scoped_settings_in(
    files: &dyn ConfigurationFiles,
    cwd: &Path,
    pyproject: &Path,
    transformer: &dyn ConfigurationTransformer,
    origin: ConfigurationOrigin<'_>,
    configuration_cache: Option<&ConfigurationCache>,
) -> Result<Project> {
    let (config_path, configuration) =
        resolve_configuration_with_cache(files, cwd, pyproject, origin, configuration_cache)?;
    Project::resolve(
        configuration,
        origin.project_root(pyproject, cwd),
        transformer,
    )
    .map(|project| project.with_config_path(config_path, files))
}

/// Extract the [`Settings`] from a given `pyproject.toml` and process the
/// configuration with the given [`ConfigurationTransformer`].
pub fn resolve_root_settings(
    pyproject: &Path,
    transformer: &dyn ConfigurationTransformer,
    origin: ConfigurationOrigin<'_>,
) -> Result<Project> {
    resolve_root_settings_in(&HostFiles, &path_dedot::CWD, pyproject, transformer, origin)
}

/// the [`Project`] the configuration file `pyproject` of `files` resolves to, as
/// [`resolve_root_settings`] resolves it, with `cwd` standing in for the current directory a
/// configuration from the user's own settings resolves its paths against
pub fn resolve_root_settings_in(
    files: &dyn ConfigurationFiles,
    cwd: &Path,
    pyproject: &Path,
    transformer: &dyn ConfigurationTransformer,
    origin: ConfigurationOrigin<'_>,
) -> Result<Project> {
    resolve_scoped_settings_in(files, cwd, pyproject, transformer, origin, None)
}

#[derive(Debug, Clone, Copy)]
/// How the configuration is provided.
pub enum ConfigurationOrigin<'a> {
    /// Origin is unknown to the caller
    Unknown,
    /// User specified path to specific configuration file
    UserSpecified,
    /// User-level configuration (e.g. in `~/.config/ruff/pyproject.toml`)
    ///
    /// The fallback directory determines where to start looking for the project's Python requirement:
    /// the current working directory for the CLI, or the editor's workspace root for the server.
    UserSettings { fallback_directory: &'a Path },
    /// In parent or higher ancestor directory of path
    Ancestor,
}

impl ConfigurationOrigin<'_> {
    /// the directory the paths of the configuration file at `path` resolve against, with `cwd`
    /// standing in for the current directory
    fn project_root<'p>(self, path: &'p Path, cwd: &'p Path) -> &'p Path {
        match self {
            Self::Unknown | Self::Ancestor => path
                .parent()
                .expect("Expected pyproject.toml file to be in parent directory"),
            Self::UserSpecified | Self::UserSettings { .. } => cwd,
        }
    }
}

/// Find all project files in a set of paths, following configured include/exclude settings.
pub fn project_files_in_path<'a>(
    paths: &[PathBuf],
    root_project: &'a RootProject,
    transformer: &(dyn ConfigurationTransformer + Sync),
) -> Result<(Vec<Result<ResolvedFile, ignore::Error>>, Resolver<'a>)> {
    // Normalize every path (e.g., convert from relative to absolute).
    let mut paths: Vec<PathBuf> = paths.iter().map(fs::normalize_path).unique().collect();

    // Search for `pyproject.toml` files in all parent directories.
    let mut resolver = Resolver::new(root_project);
    let mut seen = FxHashSet::default();
    let configuration_cache = ConfigurationCache::default();

    // Insert the directory of the root configuration to avoid parsing the configuration a second time.
    if let Some(config_path) = root_project.project.config_path() {
        seen.insert(config_path.parent().unwrap());
    }

    if resolver.is_hierarchical() {
        for path in &paths {
            for ancestor in path.ancestors() {
                if seen.insert(ancestor) {
                    if let Some(settings) = project_in(
                        ancestor,
                        transformer,
                        ConfigurationOrigin::Ancestor,
                        Some(&configuration_cache),
                    )? {
                        resolver.add(ancestor, settings);
                        // We found the closest configuration.
                        break;
                    }
                } else {
                    // We already visited this ancestor, we can stop here.
                    break;
                }
            }
        }
    }

    // Check if the paths themselves are excluded.
    if resolver.force_exclude() {
        paths.retain(|path| !is_file_excluded(path, &resolver));
        if paths.is_empty() {
            return Ok((vec![], resolver));
        }
    }

    let (first_path, rest_paths) = paths
        .split_first()
        .ok_or_else(|| anyhow!("Expected at least one path to search for Python files"))?;
    // Create the `WalkBuilder`.
    let mut builder = WalkBuilder::new(first_path);

    if let Ok(cwd) = std::env::current_dir() {
        builder.current_dir(cwd);
    }

    for path in rest_paths {
        builder.add(path);
    }
    builder.standard_filters(resolver.respect_gitignore());
    builder.hidden(false);

    builder.threads(ruff_db::max_parallelism().get().min(12));

    let walker = builder.build_parallel();

    // Run the `WalkParallel` to collect all files.
    let state = WalkPythonFilesState::new(resolver, configuration_cache);
    let mut visitor = PythonFilesVisitorBuilder::new(transformer, &state);
    walker.visit(&mut visitor);

    let (files, mut resolver) = state.finish()?;
    resolver.apply_all_overrides(files.iter().flatten().map(ResolvedFile::path), transformer)?;
    Ok((files, resolver))
}

type ResolvedFiles = Vec<Result<ResolvedFile, ignore::Error>>;

struct WalkPythonFilesState<'config> {
    is_hierarchical: bool,
    merged: std::sync::Mutex<(ResolvedFiles, Result<()>)>,
    resolver: RwLock<Resolver<'config>>,
    configuration_cache: ConfigurationCache,
}

impl<'config> WalkPythonFilesState<'config> {
    fn new(resolver: Resolver<'config>, configuration_cache: ConfigurationCache) -> Self {
        Self {
            is_hierarchical: resolver.is_hierarchical(),
            merged: std::sync::Mutex::new((Vec::new(), Ok(()))),
            resolver: RwLock::new(resolver),
            configuration_cache,
        }
    }

    fn finish(self) -> Result<(Vec<Result<ResolvedFile, ignore::Error>>, Resolver<'config>)> {
        let (files, error) = self.merged.into_inner().unwrap();
        error?;

        let deduplicated_files = deduplicate_files(files);

        Ok((deduplicated_files, self.resolver.into_inner().unwrap()))
    }
}

/// Deduplicate files by path, prioritizing `Root` files over `Nested` files.
///
/// When the same path appears both as a directly specified input (`Root`)
/// and via directory traversal (`Nested`), keep the `Root` entry and drop
/// the `Nested` entry.
///
/// Dropping the root entry means that the explicitly passed path may be
/// unintentionally ignored, since it is treated as nested and can be excluded
/// despite being requested.
///
/// Concretely, with `lint.exclude = ["foo.py"]` and `ruff check . foo.py`,
/// we must keep `Root(foo.py)` and drop `Nested(foo.py)` so `foo.py` is
/// linted as the user requested.
fn deduplicate_files(mut files: ResolvedFiles) -> ResolvedFiles {
    // Sort by path; for identical paths, prefer Root over Nested; place errors after files
    files.sort_by(|a, b| match (a, b) {
        (Ok(a_file), Ok(b_file)) => a_file.cmp(b_file),
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
        (Err(_), Err(_)) => Ordering::Equal,
    });

    files.dedup_by(|a, b| match (a, b) {
        (Ok(a_file), Ok(b_file)) => a_file.path() == b_file.path(),
        _ => false,
    });

    files
}

struct PythonFilesVisitorBuilder<'s, 'config> {
    state: &'s WalkPythonFilesState<'config>,
    transformer: &'s (dyn ConfigurationTransformer + Sync),
}

impl<'s, 'config> PythonFilesVisitorBuilder<'s, 'config> {
    fn new(
        transformer: &'s (dyn ConfigurationTransformer + Sync),
        state: &'s WalkPythonFilesState<'config>,
    ) -> Self {
        Self { state, transformer }
    }
}

struct PythonFilesVisitor<'s, 'config> {
    local_files: Vec<Result<ResolvedFile, ignore::Error>>,
    local_error: Result<()>,
    global: &'s WalkPythonFilesState<'config>,
    transformer: &'s (dyn ConfigurationTransformer + Sync),
}

impl<'config, 's> ignore::ParallelVisitorBuilder<'s> for PythonFilesVisitorBuilder<'s, 'config>
where
    'config: 's,
{
    fn build(&mut self) -> Box<dyn ignore::ParallelVisitor + 's> {
        Box::new(PythonFilesVisitor {
            local_files: vec![],
            local_error: Ok(()),
            global: self.state,
            transformer: self.transformer,
        })
    }
}

impl ParallelVisitor for PythonFilesVisitor<'_, '_> {
    fn visit(&mut self, result: std::result::Result<DirEntry, Error>) -> WalkState {
        // Respect our own exclusion behavior.
        if let Ok(entry) = &result {
            if entry.depth() > 0 {
                let path = entry.path();
                let resolver = self.global.resolver.read().unwrap();
                let settings = resolver.resolve(path);
                if let Some(file_name) = path.file_name() {
                    let file_path = Candidate::new(path);
                    let file_basename = Candidate::new(file_name);
                    if match_candidate_exclusion(
                        &file_path,
                        &file_basename,
                        &settings.file_resolver.exclude,
                    ) {
                        debug!("Ignored path via `exclude`: {path:?}");
                        return WalkState::Skip;
                    } else if match_candidate_exclusion(
                        &file_path,
                        &file_basename,
                        &settings.file_resolver.extend_exclude,
                    ) {
                        debug!("Ignored path via `extend-exclude`: {path:?}");
                        return WalkState::Skip;
                    }
                    let visited = if entry.file_type().is_some_and(|kind| kind.is_dir()) {
                        Visited::Directory
                    } else {
                        Visited::File
                    };
                    if resolver.is_out_of_scope(path, visited) {
                        debug!("Ignored path the project leaves out: {path:?}");
                        return WalkState::Skip;
                    }
                } else {
                    debug!("Ignored path due to error in parsing: {path:?}");
                    return WalkState::Skip;
                }
            }
        }

        // Search for the `pyproject.toml` file in this directory, before we visit any
        // of its contents.
        if self.global.is_hierarchical {
            if let Ok(entry) = &result {
                if entry
                    .file_type()
                    .is_some_and(|file_type| file_type.is_dir())
                {
                    match project_in(
                        entry.path(),
                        self.transformer,
                        ConfigurationOrigin::Ancestor,
                        Some(&self.global.configuration_cache),
                    ) {
                        Ok(Some(settings)) => {
                            self.global
                                .resolver
                                .write()
                                .unwrap()
                                .add(entry.path(), settings);
                        }
                        Ok(None) => {}
                        Err(err) => {
                            self.local_error = Err(err);
                            return WalkState::Quit;
                        }
                    }
                }
            }
        }

        match result {
            Ok(entry) => {
                // Ignore directories
                let resolved = if entry.file_type().is_none_or(|ft| ft.is_dir()) {
                    None
                } else if entry.depth() == 0 {
                    // Accept all files that are passed-in directly.
                    Some(ResolvedFile::Root(entry.into_path()))
                } else {
                    // Otherwise, check if the file is included.
                    let path = entry.path();
                    let resolver = self.global.resolver.read().unwrap();
                    let settings = resolver.resolve(path);
                    if settings.file_resolver.include.is_match(path) {
                        debug!("Included path via `include`: {path:?}");
                        Some(ResolvedFile::Nested(entry.into_path()))
                    } else if settings.file_resolver.extend_include.is_match(path) {
                        debug!("Included path via `extend-include`: {path:?}");
                        Some(ResolvedFile::Nested(entry.into_path()))
                    } else if resolver.project_at(path).1.has_as_python(path) {
                        debug!("Included path the project has as python: {path:?}");
                        Some(ResolvedFile::Nested(entry.into_path()))
                    } else {
                        None
                    }
                };

                if let Some(resolved) = resolved {
                    self.local_files.push(Ok(resolved));
                }
            }
            Err(err) => {
                self.local_files.push(Err(err));
            }
        }

        WalkState::Continue
    }
}

impl Drop for PythonFilesVisitor<'_, '_> {
    fn drop(&mut self) {
        let mut merged = self.global.merged.lock().unwrap();
        let (files, error) = &mut *merged;

        if files.is_empty() {
            *files = std::mem::take(&mut self.local_files);
        } else {
            files.append(&mut self.local_files);
        }

        let local_error = std::mem::replace(&mut self.local_error, Ok(()));
        if error.is_ok() {
            *error = local_error;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Ord, PartialOrd)]
pub enum ResolvedFile {
    /// File explicitly passed to the CLI
    Root(PathBuf),
    /// File in a sub-directory
    Nested(PathBuf),
}

impl ResolvedFile {
    pub fn into_path(self) -> PathBuf {
        match self {
            ResolvedFile::Root(path) => path,
            ResolvedFile::Nested(path) => path,
        }
    }

    pub fn path(&self) -> &Path {
        match self {
            ResolvedFile::Root(root) => root.as_path(),
            ResolvedFile::Nested(root) => root.as_path(),
        }
    }

    pub fn file_name(&self) -> &OsStr {
        let path = self.path();
        path.file_name().unwrap_or(path.as_os_str())
    }

    pub fn is_root(&self) -> bool {
        matches!(self, ResolvedFile::Root(_))
    }
}

/// Return `true` if the Python file at [`Path`] is _not_ excluded.
pub fn project_file_at_path(
    path: &Path,
    resolver: &mut Resolver,
    transformer: &dyn ConfigurationTransformer,
) -> Result<bool> {
    // Normalize the path (e.g., convert from relative to absolute).
    let path = fs::normalize_path(path);

    // Search for `pyproject.toml` files in all parent directories.
    if resolver.is_hierarchical() {
        for ancestor in path.ancestors() {
            if let Some(settings) =
                project_in(ancestor, transformer, ConfigurationOrigin::Unknown, None)?
            {
                resolver.add(ancestor, settings);
                break;
            }
        }
    }

    // Check exclusions.
    Ok(!is_file_excluded(&path, resolver))
}

/// Return `true` if the given top-level [`Path`] should be excluded.
fn is_file_excluded(path: &Path, resolver: &Resolver) -> bool {
    if resolver.is_out_of_scope(path, Visited::Alone) {
        debug!("Ignored path the project leaves out: {path:?}");
        return true;
    }
    // TODO(charlie): Respect gitignore.
    for path in path.ancestors() {
        // an override sets no exclusions of the project's
        let settings = &resolver.project_at(path).1.settings;
        if let Some(file_name) = path.file_name() {
            let file_path = Candidate::new(path);
            let file_basename = Candidate::new(file_name);
            if match_candidate_exclusion(
                &file_path,
                &file_basename,
                &settings.file_resolver.exclude,
            ) {
                debug!("Ignored path via `exclude`: {path:?}");
                return true;
            } else if match_candidate_exclusion(
                &file_path,
                &file_basename,
                &settings.file_resolver.extend_exclude,
            ) {
                debug!("Ignored path via `extend-exclude`: {path:?}");
                return true;
            }
        } else {
            break;
        }
        if path == settings.file_resolver.project_root {
            // Bail out; we'd end up past the project root on the next iteration
            // (excludes etc. are thus "rooted" to the project).
            break;
        }
    }
    false
}

/// Return `true` if the given file should be ignored based on the exclusion
/// criteria.
#[inline]
pub fn match_exclusion<P: AsRef<Path>, R: AsRef<Path>>(
    file_path: P,
    file_basename: R,
    exclusion: &GlobSet,
) -> bool {
    match_candidate_exclusion(
        &Candidate::new(file_path.as_ref()),
        &Candidate::new(file_basename.as_ref()),
        exclusion,
    )
}

/// Return `true` if the given candidates should be ignored based on the exclusion
/// criteria.
fn match_candidate_exclusion(
    file_path: &Candidate,
    file_basename: &Candidate,
    exclusion: &GlobSet,
) -> bool {
    if exclusion.is_empty() {
        return false;
    }
    exclusion.is_match_candidate(file_path) || exclusion.is_match_candidate(file_basename)
}

#[derive(Debug, Copy, Clone)]
pub enum ExclusionKind {
    /// The exclusion came from the `exclude` setting.
    Exclude,
    /// The exclusion came from the `extend-exclude` setting.
    ExtendExclude,
    /// The exclusion came from the `lint.exclude` setting.
    LintExclude,
    /// The exclusion came from the `lint.extend-exclude` setting.
    FormatExclude,
}

impl std::fmt::Display for ExclusionKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExclusionKind::Exclude => write!(f, "exclude"),
            ExclusionKind::ExtendExclude => write!(f, "extend-exclude"),
            ExclusionKind::LintExclude => write!(f, "lint.exclude"),
            ExclusionKind::FormatExclude => write!(f, "lint.extend-exclude"),
        }
    }
}

/// Return the [`ExclusionKind`] for a given [`Path`], if the path or any of its ancestors match
/// any of the exclusion criteria.
pub fn match_any_exclusion(
    path: &Path,
    resolver_settings: &FileResolverSettings,
    lint_exclude: Option<&GlobSet>,
    format_exclude: Option<&GlobSet>,
) -> Option<ExclusionKind> {
    for path in path.ancestors() {
        if let Some(basename) = path.file_name() {
            let path = Candidate::new(path);
            let basename = Candidate::new(basename);
            if match_candidate_exclusion(&path, &basename, &resolver_settings.exclude) {
                return Some(ExclusionKind::Exclude);
            }
            if match_candidate_exclusion(&path, &basename, &resolver_settings.extend_exclude) {
                return Some(ExclusionKind::ExtendExclude);
            }
            if let Some(lint_exclude) = lint_exclude {
                if match_candidate_exclusion(&path, &basename, lint_exclude) {
                    return Some(ExclusionKind::LintExclude);
                }
            }
            if let Some(format_exclude) = format_exclude {
                if match_candidate_exclusion(&path, &basename, format_exclude) {
                    return Some(ExclusionKind::FormatExclude);
                }
            }
        }
        if path == resolver_settings.project_root {
            // Bail out; we'd end up past the project root on the next iteration
            // (excludes etc. are thus "rooted" to the project).
            break;
        }
    }
    None
}

#[derive(Debug, Copy, Clone)]
pub enum InclusionKind {
    /// The inclusion came from the `include` setting.
    Include,
    /// The inclusion came from the `extend-include` setting.
    ExtendInclude,
}

impl std::fmt::Display for InclusionKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InclusionKind::Include => write!(f, "include"),
            InclusionKind::ExtendInclude => write!(f, "extend-include"),
        }
    }
}

/// Return the [`InclusionKind`] for a given [`Path`], if the path match any of the inclusion
/// criteria.
pub fn match_any_inclusion(
    path: &Path,
    resolver_settings: &FileResolverSettings,
) -> Option<InclusionKind> {
    if resolver_settings.include.is_match(path) {
        Some(InclusionKind::Include)
    } else if resolver_settings.extend_include.is_match(path) {
        Some(InclusionKind::ExtendInclude)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{File, create_dir};
    use std::path::Path;

    use anyhow::Result;
    use globset::GlobSet;
    use itertools::Itertools;
    use path_absolutize::Absolutize;
    use tempfile::TempDir;

    use ruff_linter::settings::{
        TargetVersion,
        types::{FilePattern, GlobPath, PythonVersion},
    };

    use crate::configuration::Configuration;
    use crate::pyproject::find_settings_toml;
    use crate::resolver::{
        ConfigurationOrigin, ConfigurationTransformer, Project, PyprojectDiscoveryStrategy,
        ResolvedFile, Resolver, RootProject, is_file_excluded, match_exclusion,
        project_files_in_path, resolve_root_settings,
    };
    use crate::tests::test_resource_path;

    struct NoOpTransformer;

    impl ConfigurationTransformer for NoOpTransformer {
        fn transform(&self, config: Configuration) -> Configuration {
            config
        }
    }

    #[test]
    fn resolve_root_settings_normalizes_configuration_path() -> Result<()> {
        let root = TempDir::new()?;
        let config_path = root.path().join("ruff.toml");
        File::create(&config_path)?;
        let resolved = resolve_root_settings(
            &root.path().join("sub/../ruff.toml"),
            &NoOpTransformer,
            ConfigurationOrigin::Ancestor,
        )?;
        assert_eq!(resolved.config_path(), Some(config_path.as_path()));
        Ok(())
    }

    #[test]
    fn rooted_exclusion() -> Result<()> {
        let package_root = test_resource_path("package");
        let root_project = RootProject {
            strategy: PyprojectDiscoveryStrategy::Hierarchical,
            project: resolve_root_settings(
                &find_settings_toml(&package_root)?.unwrap(),
                &NoOpTransformer,
                ConfigurationOrigin::Ancestor,
            )?,
        };
        let resolver = Resolver::new(&root_project);
        // src/app.py should not be excluded even if it lives in a hierarchy that should
        // be excluded by virtue of the pyproject.toml having `resources/*` in
        // it.
        assert!(!is_file_excluded(
            &package_root.join("src/app.py"),
            &resolver,
        ));
        // However, resources/ignored.py should be ignored, since that `resources` is
        // beneath the package root.
        assert!(is_file_excluded(
            &package_root.join("resources/ignored.py"),
            &resolver,
        ));
        Ok(())
    }

    #[test]
    fn find_python_files() -> Result<()> {
        // Initialize the filesystem:
        //   root
        //   ├── file1.py
        //   ├── dir1.py
        //   │   └── file2.py
        //   └── dir2.py
        let tmp_dir = TempDir::new()?;
        let root = tmp_dir.path();
        let file1 = root.join("file1.py");
        let dir1 = root.join("dir1.py");
        let file2 = dir1.join("file2.py");
        let dir2 = root.join("dir2.py");
        File::create(&file1)?;
        create_dir(dir1)?;
        File::create(&file2)?;
        create_dir(dir2)?;

        let (paths, _) = project_files_in_path(
            &[root.to_path_buf()],
            &RootProject {
                strategy: PyprojectDiscoveryStrategy::Fixed,
                project: Project::resolve(Configuration::default(), root, &NoOpTransformer)?,
            },
            &NoOpTransformer,
        )?;
        let paths = paths
            .into_iter()
            .flatten()
            .map(ResolvedFile::into_path)
            .sorted()
            .collect::<Vec<_>>();
        assert_eq!(paths, [file2, file1]);

        Ok(())
    }

    fn make_exclusion(file_pattern: FilePattern) -> GlobSet {
        let mut builder = globset::GlobSetBuilder::new();
        file_pattern.add_to(&mut builder).unwrap();
        builder.build().unwrap()
    }

    #[test]
    fn exclusions() {
        let project_root = Path::new("/tmp/");

        let path = Path::new("foo").absolutize_from(project_root);
        let exclude =
            FilePattern::User("foo".to_string(), GlobPath::normalize("foo", project_root));
        let file_path = &path;
        let file_basename = path.file_name().unwrap();
        assert!(match_exclusion(
            file_path,
            file_basename,
            &make_exclusion(exclude),
        ));

        let path = Path::new("foo/bar").absolutize_from(project_root);
        let exclude =
            FilePattern::User("bar".to_string(), GlobPath::normalize("bar", project_root));
        let file_path = &path;
        let file_basename = path.file_name().unwrap();
        assert!(match_exclusion(
            file_path,
            file_basename,
            &make_exclusion(exclude),
        ));

        let path = Path::new("foo/bar/baz.py").absolutize_from(project_root);
        let exclude = FilePattern::User(
            "baz.py".to_string(),
            GlobPath::normalize("baz.py", project_root),
        );
        let file_path = &path;
        let file_basename = path.file_name().unwrap();
        assert!(match_exclusion(
            file_path,
            file_basename,
            &make_exclusion(exclude),
        ));

        let path = Path::new("foo/bar").absolutize_from(project_root);
        let exclude = FilePattern::User(
            "foo/bar".to_string(),
            GlobPath::normalize("foo/bar", project_root),
        );
        let file_path = &path;
        let file_basename = path.file_name().unwrap();
        assert!(match_exclusion(
            file_path,
            file_basename,
            &make_exclusion(exclude),
        ));

        let path = Path::new("foo/bar/baz.py").absolutize_from(project_root);
        let exclude = FilePattern::User(
            "foo/bar/baz.py".to_string(),
            GlobPath::normalize("foo/bar/baz.py", project_root),
        );
        let file_path = &path;
        let file_basename = path.file_name().unwrap();
        assert!(match_exclusion(
            file_path,
            file_basename,
            &make_exclusion(exclude),
        ));

        let path = Path::new("foo/bar/baz.py").absolutize_from(project_root);
        let exclude = FilePattern::User(
            "foo/bar/*.py".to_string(),
            GlobPath::normalize("foo/bar/*.py", project_root),
        );
        let file_path = &path;
        let file_basename = path.file_name().unwrap();
        assert!(match_exclusion(
            file_path,
            file_basename,
            &make_exclusion(exclude),
        ));

        let path = Path::new("foo/bar/baz.py").absolutize_from(project_root);
        let exclude =
            FilePattern::User("baz".to_string(), GlobPath::normalize("baz", project_root));
        let file_path = &path;
        let file_basename = path.file_name().unwrap();
        assert!(!match_exclusion(
            file_path,
            file_basename,
            &make_exclusion(exclude),
        ));
    }

    #[test]
    fn project_requires_python_overrides_user_target_version() -> Result<()> {
        let user = TempDir::new()?;
        let config = user.path().join("ruff.toml");
        std::fs::write(&config, "target-version = 'py39'")?;
        let project = TempDir::new()?;
        std::fs::write(
            project.path().join("pyproject.toml"),
            r"
            [project]
            requires-python = '>=3.12'
            ",
        )?;

        let resolved = resolve_root_settings(
            &config,
            &NoOpTransformer,
            ConfigurationOrigin::UserSettings {
                fallback_directory: project.path(),
            },
        )?;
        assert_eq!(
            resolved.settings.linter.unresolved_target_version.0,
            Some(PythonVersion::Py312.into())
        );
        Ok(())
    }

    #[test]
    fn extend_respects_target_version() -> Result<()> {
        let tmp_dir = TempDir::new()?;
        let root = tmp_dir.path();

        let ruff_toml = root.join("ruff.toml");
        std::fs::write(&ruff_toml, "target-version = \"py310\"")?;

        let dot_ruff_toml = root.join(".ruff.toml");
        std::fs::write(&dot_ruff_toml, "extend = \"ruff.toml\"")?;

        let pyproject_toml = root.join("pyproject.toml");
        std::fs::write(
            &pyproject_toml,
            r#"[project]
name = "repro-ruff"
version = "0.1.0"
requires-python = ">=3.13"
"#,
        )?;

        let main_py = root.join("main.py");
        std::fs::write(
            &main_py,
            r#"from typing import TypeAlias

A: TypeAlias = str | int
"#,
        )?;

        let resolved = resolve_root_settings(
            &dot_ruff_toml,
            &NoOpTransformer,
            ConfigurationOrigin::Ancestor,
        )?;
        assert_eq!(
            resolved.settings.linter.unresolved_target_version,
            TargetVersion(Some(PythonVersion::Py310.into()))
        );

        Ok(())
    }
}
