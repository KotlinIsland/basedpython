//! the isort configuration ruff sorts a file's imports with
//!
//! an import added to a file is placed where `by lint --select I001 --fix` would put it, so
//! adding one never leaves a block ruff then reports as unsorted. ruff reads its configuration
//! the way `by lint` does: from the project's `[tool.basedpython]` or `basedpython.toml`, which
//! [`LinterConfiguration`] finds, and where it has neither, from the closest `ruff.toml`,
//! `.ruff.toml` or `pyproject.toml` with a `[tool.ruff]` table above the file, then from the user's
//! own configuration, and otherwise its defaults with the `target-version` the closest
//! `requires-python` implies. this resolves it with the same `ruff_workspace` code, so the two
//! agree on sections, known modules and order
//!
//! the configuration files are read through the database's [`System`], as everything else the
//! project reads is, but not tracked by it: they need not be in a directory the server watches,
//! as the user's own configuration is not. a resolved configuration is cached instead with the
//! revision of every file resolving it looked at, including the ones it found missing, and used
//! again only while each is unchanged, so an edit to a configuration file, to a file it
//! `extend`s, or a configuration file created closer to the file is seen by the next import
//! added
//!
//! whether a module is the project's own is decided, as ruff decides it, by looking for it in
//! the configured `src` directories. that lookup goes through the database's files, which keep
//! what they found until the server reports a change, so a completion offering hundreds of
//! imports doesn't look at the file system for each

use std::borrow::Cow;
use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use ruff_db::file_revision::FileRevision;
use ruff_db::files::{DirectoryListing, FileError, directory_listing, system_path_to_file};
use ruff_db::parsed::ParsedModuleRef;
use ruff_db::system::{FileType, System, SystemPath, SystemPathBuf};
use ruff_linter::linter::lint_fix;
use ruff_linter::package::PackageRoot;
use ruff_linter::packaging::{DirectoryEntry, EntryKind, PackageFiles, detect_package_root_in};
use ruff_linter::rules::isort::SORTING_RULES;
use ruff_linter::rules::isort::placement::{ImportOrder, sort_import_statements_in};
use ruff_linter::settings::LinterSettings;
use ruff_linter::settings::flags::Noqa;
use ruff_linter::source_kind::SourceKind;
use ruff_python_ast::script::ScriptTag;
use ruff_python_ast::{PySourceType, PythonVersion};
use ruff_workspace::configuration::Configuration;
use ruff_workspace::files::{ConfigurationFiles, GlobResult, glob_by_listing};
use ruff_workspace::pyproject::{
    find_fallback_target_version_in, find_settings_toml_in, user_settings_toml_in,
};
use ruff_workspace::resolver::{
    ConfigurationOrigin, ConfigurationTransformer, Project, Visited, match_any_exclusion,
    resolve_root_settings_in,
};
use rustc_hash::FxHashMap;
use ty_project::Db;
use ty_project::build_output::is_build_output;
use ty_project::linter::{LayoutRoots, LinterConfiguration};
use ty_project::metadata::ProjectMetadata;
use ty_project::metadata::pyproject::ConfigurationNames;
use ty_project::metadata::{project_configuration_candidates, user_configuration_candidates};
use ty_python_core::ProgramFile;
use ty_python_semantic::importer::Importer;

/// an importer for `file` that adds each import where ruff's isort configuration sorts it, read
/// the first time an import is placed
pub(crate) fn importer<'a>(
    db: &'a dyn Db,
    file: ProgramFile<'a>,
    parsed: &'a ParsedModuleRef,
) -> Importer<'a> {
    Importer::new(db, file, parsed).sorted_by(move || order(db, file))
}

/// the order ruff's isort configuration sorts the imports of `file` in, or `None` for a file
/// that is not on disk. a notebook's cells are each sorted in this order on their own
fn order<'a>(db: &'a dyn Db, file: ProgramFile<'a>) -> Option<ImportOrder<ProjectFiles<'a>>> {
    let path = file.file(db).path(db).as_system_path()?.as_std_path();
    let files = ProjectFiles(db);
    let metadata = db.project().metadata(db);
    let config = IsortConfig::new(
        db.system(),
        metadata.configuration_names(),
        Some(metadata),
        &files,
        path.parent().unwrap_or(path),
        Some(path),
        db.project().root(db).as_std_path(),
    );
    Some(ImportOrder::new(
        config.settings,
        config.package_root,
        config.target_version,
        files,
    ))
}

/// the project whose settings the file at `path` is linted and formatted with, its overrides for
/// the file applied, or `None` where the project leaves the file out. a file with no path is given
/// the settings of the project's root
pub fn linter_project(db: &dyn Db, path: Option<&SystemPath>) -> Option<Arc<Project>> {
    let root = db.project().root(db).as_std_path();
    let metadata = db.project().metadata(db);
    let path = path.map(SystemPath::as_std_path);
    let settings = settings_for(
        db.system(),
        metadata.configuration_names(),
        Some(metadata),
        path.map_or(root, |path| path.parent().unwrap_or(path)),
        path,
        root,
    );
    if settings.leaves_out {
        return None;
    }
    // the settings are resolved without reading the files of a system other than the host's, which
    // tell a script and what a build wrote
    if settings.is_basedpythons
        && let Some(path) = path.and_then(SystemPath::from_std_path)
    {
        let is_excluded_script = || {
            db.project().settings(db).src().exclude_scripts
                && db
                    .system()
                    .read_to_string(path)
                    .is_ok_and(|source| ScriptTag::parse(&source).is_some())
        };
        let is_built = || {
            path.ancestors()
                .skip(1)
                .take_while(|directory| *directory != db.project().root(db))
                .any(|directory| is_build_output(db.system(), directory))
        };
        if is_excluded_script() || is_built() {
            return None;
        }
    }
    Some(settings.project.clone())
}

/// ruff's rules about the imports of the module at `path`
pub(crate) struct ModuleImports<'a> {
    system: &'a dyn System,
    path: &'a Path,
    directory: &'a Path,
    settings: Arc<RuffSettings>,
}

impl<'a> ModuleImports<'a> {
    /// `None` where ruff's configuration excludes the module from linting
    pub(crate) fn new(
        system: &'a dyn System,
        metadata: &ProjectMetadata,
        path: &'a Path,
        project_root: &Path,
    ) -> Option<Self> {
        let directory = path.parent().unwrap_or(path);
        let settings = settings_for(
            system,
            metadata.configuration_names(),
            Some(metadata),
            directory,
            Some(path),
            project_root,
        );
        let is_excluded = settings.leaves_out
            || match_any_exclusion(
                path,
                &settings.project.settings.file_resolver,
                Some(&settings.linter.exclude),
                None,
            )
            .is_some();
        (!is_excluded).then_some(Self {
            system,
            path,
            directory,
            settings,
        })
    }

    /// whether every module is to have the import of `qualified_name` bound as `bound_name`
    pub(crate) fn requires(&self, qualified_name: &str, bound_name: &str) -> bool {
        let required = &self.settings.linter.isort.required_imports;
        required.iter().any(|required| {
            required.bound_name() == bound_name
                && required.qualified_name().to_string() == qualified_name
        })
    }

    /// `source`, the contents of the module, with its imports sorted as ruff's *Organize imports*
    /// sorts them, or `None` where that changes nothing: where they are sorted already, and where
    /// `source` does not parse
    pub(crate) fn sorted(&self, source: &str, source_type: PySourceType) -> Option<String> {
        let mut linter = LinterSettings::clone(&self.settings.linter);
        linter.rules = SORTING_RULES.into_iter().collect();
        let package_root =
            detect_package_root_in(&SystemFiles(self.system), self.directory, &linter);
        let source = SourceKind::Python {
            code: source.to_string(),
            is_stub: source_type.is_stub(),
            is_basedpython: source_type.is_basedpython(),
        };
        let fixed = lint_fix(
            self.path,
            package_root.map(PackageRoot::root),
            Noqa::Enabled,
            self.settings.project.settings.unsafe_fixes,
            &linter,
            &source,
            source_type,
        )
        .ok()?;
        if fixed.result.has_invalid_syntax() {
            return None;
        }
        match fixed.transformed {
            Cow::Borrowed(_) => None,
            Cow::Owned(sorted) => Some(sorted.source_code().to_string()),
        }
    }
}

/// the isort settings that apply to one file, and what isort needs to know about the file to
/// categorize its imports
pub(crate) struct IsortConfig<'a> {
    settings: Arc<LinterSettings>,
    package_root: Option<PathBuf>,
    target_version: PythonVersion,
    system: &'a dyn System,
}

impl<'a> IsortConfig<'a> {
    /// the configuration that applies to the file at `path`. `project_root` stands in for the
    /// directory ruff resolves `src` against when no configuration file is found
    pub(crate) fn for_file(
        system: &'a dyn System,
        names: ConfigurationNames,
        path: &Path,
        project_root: &Path,
    ) -> Self {
        Self::new(
            system,
            names,
            None,
            &SystemFiles(system),
            path.parent().unwrap_or(path),
            Some(path),
            project_root,
        )
    }

    /// the configuration that applies to a file in `directory`, without a per-file target
    /// version, which only a file's path can match
    pub(crate) fn for_directory(
        system: &'a dyn System,
        names: ConfigurationNames,
        directory: &Path,
        project_root: &Path,
    ) -> Self {
        Self::new(
            system,
            names,
            None,
            &SystemFiles(system),
            directory,
            None,
            project_root,
        )
    }

    /// the configuration of a file in `directory`, its package found in `files`
    fn new(
        system: &'a dyn System,
        names: ConfigurationNames,
        metadata: Option<&ProjectMetadata>,
        files: &dyn PackageFiles,
        directory: &Path,
        file: Option<&Path>,
        project_root: &Path,
    ) -> Self {
        let settings = settings_for(system, names, metadata, directory, file, project_root)
            .linter
            .clone();
        let package_root =
            detect_package_root_in(files, directory, &settings).map(Path::to_path_buf);
        let target_version = file
            .map_or(settings.unresolved_target_version, |file| {
                settings.resolve_target_version(file)
            })
            .linter_version();
        Self {
            settings,
            package_root,
            target_version,
            system,
        }
    }

    /// isort's default configuration, for a file no configuration file applies to, its modules
    /// looked up on `system`
    pub(crate) fn defaults(system: &'a dyn System) -> Self {
        let settings = Arc::new(LinterSettings::default());
        let target_version = settings.unresolved_target_version.linter_version();
        Self {
            settings,
            package_root: None,
            target_version,
            system,
        }
    }

    /// the order this configuration sorts imports in, as the editor's quick fixes place them
    pub(crate) fn into_order(self) -> ImportOrder<SystemFiles<'a>> {
        ImportOrder::new(
            self.settings,
            self.package_root,
            self.target_version,
            SystemFiles(self.system),
        )
    }

    /// the linter settings ruff reads, and the package root of the file they are for
    #[cfg(test)]
    pub(crate) fn settings(&self) -> (&LinterSettings, Option<&Path>) {
        (&self.settings, self.package_root.as_deref())
    }

    /// `source`, a run of import statements, as ruff's `I001` fix sorts and writes them, or
    /// `None` for source with anything else in it, a comment among them
    pub(crate) fn sort(&self, source: &str, source_type: PySourceType) -> Option<String> {
        sort_import_statements_in(
            source,
            &self.settings,
            &SystemFiles(self.system),
            self.package_root.as_deref().map(PackageRoot::root),
            source_type,
            self.target_version,
        )
    }
}

/// the files of the database, which remember what they found at a path until the server reports
/// a change to it
pub(crate) struct ProjectFiles<'db>(&'db dyn Db);

impl PackageFiles for ProjectFiles<'_> {
    fn is_file(&self, path: &Path) -> bool {
        SystemPath::from_std_path(path)
            .is_some_and(|path| system_path_to_file(self.0, path).is_ok())
    }

    fn is_directory(&self, path: &Path) -> bool {
        SystemPath::from_std_path(path).is_some_and(|path| {
            matches!(
                system_path_to_file(self.0, path),
                Err(FileError::IsADirectory)
            )
        })
    }

    fn read_directory(&self, path: &Path) -> Vec<DirectoryEntry> {
        SystemPath::from_std_path(path)
            .and_then(|path| directory_listing(self.0, path).ok())
            .into_iter()
            .flat_map(DirectoryListing::iter)
            .map(|(name, file_type)| DirectoryEntry {
                name: name.to_string(),
                kind: entry_kind(file_type),
            })
            .collect()
    }

    /// read through the database's [`System`] but not tracked by it, as the configuration files
    /// are: a basedpython configuration can be in a directory above the project
    fn read_to_string(&self, path: &Path) -> Option<String> {
        read_to_string(self.0.system(), path)
    }
}

/// the files of a [`System`], looked at each time they are asked about
pub(crate) struct SystemFiles<'a>(&'a dyn System);

impl PackageFiles for SystemFiles<'_> {
    fn is_file(&self, path: &Path) -> bool {
        SystemPath::from_std_path(path).is_some_and(|path| self.0.is_file(path))
    }

    fn is_directory(&self, path: &Path) -> bool {
        SystemPath::from_std_path(path).is_some_and(|path| self.0.is_directory(path))
    }

    fn read_directory(&self, path: &Path) -> Vec<DirectoryEntry> {
        SystemPath::from_std_path(path)
            .and_then(|path| self.0.read_directory(path).ok())
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                Some(DirectoryEntry {
                    name: entry.path().file_name()?.to_string(),
                    kind: entry_kind(entry.file_type()),
                })
            })
            .collect()
    }

    fn read_to_string(&self, path: &Path) -> Option<String> {
        read_to_string(self.0, path)
    }
}

fn entry_kind(file_type: FileType) -> EntryKind {
    match file_type {
        FileType::File => EntryKind::File,
        FileType::Directory => EntryKind::Directory,
        FileType::Symlink => EntryKind::Symlink,
    }
}

fn read_to_string(system: &dyn System, path: &Path) -> Option<String> {
    SystemPath::from_std_path(path).and_then(|path| system.read_to_string(path).ok())
}

/// the configuration files of a [`System`], recording the revision of every file looked at:
/// `None` for one that is missing
struct RecordedFiles<'a> {
    system: &'a dyn System,
    revisions: RefCell<Vec<(PathBuf, Option<FileRevision>)>>,
    /// the layout of the project the files configure, where basedpython's configuration does
    layout: RefCell<Option<LayoutRoots>>,
}

impl RecordedFiles<'_> {
    fn revision(&self, path: &Path) -> Option<FileRevision> {
        let revision = file_revision(self.system, path);
        self.revisions
            .borrow_mut()
            .push((path.to_path_buf(), revision));
        revision
    }
}

impl ConfigurationFiles for RecordedFiles<'_> {
    fn is_file(&self, path: &Path) -> bool {
        self.revision(path).is_some()
    }

    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        self.revision(path);
        let path = SystemPath::from_std_path(path)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a UTF-8 path"))?;
        self.system.read_to_string(path)
    }

    fn glob(&self, pattern: &str) -> GlobResult {
        let list = |directory: &Path| {
            SystemPath::from_std_path(directory)
                .and_then(|directory| self.system.read_directory(directory).ok())
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| {
                    let is_directory = entry.file_type().is_directory();
                    (entry.into_path().into_std_path_buf(), is_directory)
                })
                .collect()
        };
        let exists = |path: &Path| {
            SystemPath::from_std_path(path).is_some_and(|path| self.system.path_exists(path))
        };
        glob_by_listing(pattern, &list, &exists)
    }
}

/// the revision of the file at `path`, or `None` when there is none
fn file_revision(system: &dyn System, path: &Path) -> Option<FileRevision> {
    let metadata = system
        .path_metadata(SystemPath::from_std_path(path)?)
        .ok()?;
    metadata.file_type().is_file().then(|| metadata.revision())
}

struct Unchanged;

impl ConfigurationTransformer for Unchanged {
    fn transform(&self, config: Configuration) -> Configuration {
        config
    }
}

/// whether the project leaves a file out, and which of its overrides the file is given
type Applied = (bool, Box<[usize]>);

/// the settings resolved for a directory, and the revision of every file resolving them looked
/// at
struct Resolved {
    revisions: Vec<(PathBuf, Option<FileRevision>)>,
    /// the metadata of the project the settings were resolved for, where it was given
    metadata: Option<ProjectMetadata>,
    project: Arc<Project>,
    /// the layout of a project of basedpython's, which decides its source roots
    layout: Option<LayoutRoots>,
    /// whether basedpython's configuration configures the project
    is_basedpythons: bool,
    /// the settings, by what applies to the file
    settings: Mutex<FxHashMap<Applied, Arc<RuffSettings>>>,
}

impl Resolved {
    fn is_current(&self, system: &dyn System, metadata: Option<&ProjectMetadata>) -> bool {
        self.metadata.as_ref() == metadata
            && self
                .layout
                .as_ref()
                .is_none_or(|layout| layout.is_current(system))
            && self
                .revisions
                .iter()
                .all(|(path, revision)| file_revision(system, path) == *revision)
    }

    /// the settings of `file`, a file of the directory, or of any with no path of its own
    fn settings_of(&self, file: Option<&Path>) -> Arc<RuffSettings> {
        let (leaves_out, applied) = file
            .map(|file| {
                (
                    self.project.leaves_out(file, Visited::Alone),
                    self.project.overrides_of(file),
                )
            })
            .unwrap_or_default();
        let mut settings = self
            .settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        settings
            .entry((leaves_out, applied))
            .or_insert_with_key(|(leaves_out, applied)| {
                let project = if applied.is_empty() {
                    self.project.clone()
                } else {
                    let root = &self.project.settings.file_resolver.project_root;
                    let project = self.project.with_overrides(applied, &Unchanged);
                    Arc::new(project.unwrap_or_else(|error| {
                        warn_of_invalid(&error);
                        Project::fallback(root)
                    }))
                };
                Arc::new(RuffSettings {
                    linter: Arc::new(project.settings.linter.clone()),
                    project,
                    leaves_out: *leaves_out,
                    is_basedpythons: self.is_basedpythons,
                })
            })
            .clone()
    }
}

/// the settings ruff sorts a file's imports with
struct RuffSettings {
    /// the linter's settings of `project`
    linter: Arc<LinterSettings>,
    project: Arc<Project>,
    /// whether the project leaves the file out
    leaves_out: bool,
    /// whether basedpython's configuration configures the project
    is_basedpythons: bool,
}

fn warn_of_invalid(error: &dyn std::fmt::Display) {
    tracing::warn!("The linter's defaults are used, as its configuration is invalid: {error:#}");
}

/// the resolved settings, by the directory, project root and user configuration directory they
/// were resolved for, and whether an editor configures the project
static RESOLVED: LazyLock<Mutex<FxHashMap<ResolvedKey, Arc<Resolved>>>> =
    LazyLock::new(Mutex::default);

type ResolvedKey = (
    PathBuf,
    PathBuf,
    Option<SystemPathBuf>,
    ConfigurationNames,
    bool,
);

/// the settings ruff reads for a file in `directory`, from the cache while no file resolving them
/// looked at has changed. `metadata` is of the project the file is checked in, whose
/// configuration can come from an editor as well as from the files above `directory`
fn settings_for(
    system: &dyn System,
    names: ConfigurationNames,
    metadata: Option<&ProjectMetadata>,
    directory: &Path,
    file: Option<&Path>,
    project_root: &Path,
) -> Arc<RuffSettings> {
    let metadata = metadata.filter(|metadata| {
        names == ConfigurationNames::Basedpython && metadata.is_configured_by_an_editor()
    });
    let user_config_directory = system.user_config_directory();
    let key = (
        directory.to_path_buf(),
        project_root.to_path_buf(),
        user_config_directory.clone(),
        names,
        metadata.is_some(),
    );
    let cached = RESOLVED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .cloned();
    if let Some(resolved) = cached
        && resolved.is_current(system, metadata)
    {
        return resolved.settings_of(file);
    }
    let files = RecordedFiles {
        system,
        revisions: RefCell::default(),
        layout: RefCell::default(),
    };
    let basedpythons = match names {
        ConfigurationNames::Basedpython => basedpythons_project(&files, metadata, directory),
        ConfigurationNames::Ty => None,
    };
    let is_basedpythons = basedpythons.is_some();
    let project = basedpythons.unwrap_or_else(|| {
        resolve(
            &files,
            directory,
            project_root,
            user_config_directory.as_deref(),
            &EditorsOptions::new(metadata, &files, project_root),
        )
    });
    let resolved = Arc::new(Resolved {
        revisions: files.revisions.into_inner(),
        layout: files.layout.into_inner(),
        is_basedpythons,
        metadata: metadata.cloned(),
        project: Arc::new(project),
        settings: Mutex::default(),
    });
    RESOLVED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key, resolved.clone());
    resolved.settings_of(file)
}

/// the project of `directory` where basedpython's configuration configures it. `metadata` is of a
/// project an editor configures
fn basedpythons_project(
    files: &RecordedFiles,
    metadata: Option<&ProjectMetadata>,
    directory: &Path,
) -> Option<Project> {
    let directory = SystemPath::from_std_path(directory)?;
    // finding the project reads its configuration past `files`
    let ruffs = directory
        .ancestors()
        .flat_map(|ancestor| [".ruff.toml", "ruff.toml"].map(|name| ancestor.join(name)));
    for path in project_configuration_candidates(directory, false)
        .into_iter()
        .chain(user_configuration_candidates(files.system))
        .chain(ruffs)
    {
        files.revision(path.as_std_path());
    }
    let to_project = |metadata: &ProjectMetadata| {
        files.layout.replace(metadata.layout_roots(files.system));
        metadata
            .to_linter_project(files.system, files, &Unchanged)
            .map(Some)
    };
    let project = if let Some(metadata) = metadata
        && metadata.is_configured_by_a_selected_file()
    {
        to_project(metadata)
    } else {
        LinterConfiguration::discover(directory, files.system, files).and_then(|configuration| {
            match configuration {
                LinterConfiguration::Basedpython(found) => match metadata {
                    Some(metadata) if metadata.root() == found.root() => to_project(metadata),
                    Some(metadata) => to_project(&found.with_an_editors_options_of(metadata)),
                    None => to_project(&found),
                },
                LinterConfiguration::User(user) => to_project(
                    metadata
                        .filter(|metadata| metadata.has_an_editors_linter_options())
                        .unwrap_or(&user),
                ),
                // where ruff's configuration applies, the editor's options are set over it
                LinterConfiguration::Ruff
                    if let Some(metadata) =
                        metadata.filter(|metadata| metadata.has_an_editors_linter_options())
                        && !is_configured_by_ruff(files, directory) =>
                {
                    to_project(metadata)
                }
                LinterConfiguration::Ruff => Ok(None),
            }
        })
    };
    // a mistake in basedpython's configuration does not make ruff's the one that is read
    project.unwrap_or_else(|error| {
        warn_of_invalid(&error);
        Some(Project::fallback(directory.as_std_path()))
    })
}

/// whether a configuration file of ruff's applies to `directory`, the user's own included
fn is_configured_by_ruff(files: &RecordedFiles, directory: &SystemPath) -> bool {
    find_settings_toml_in(files, directory.as_std_path())
        .ok()
        .flatten()
        .is_some()
        || files
            .system
            .user_config_directory()
            .is_some_and(|directory| {
                user_settings_toml_in(files, directory.as_std_path()).is_some()
            })
}

/// what an editor sets of `by lint` and `by format`, over what ruff's configuration sets.
/// `overrides` are basedpython's, and are not applied to a project configured for ruff.
/// `None` where the editor sets nothing, or something invalid, which leaves ruff's as it is
struct EditorsOptions(Option<Configuration>);

impl EditorsOptions {
    fn new(metadata: Option<&ProjectMetadata>, files: &RecordedFiles, project_root: &Path) -> Self {
        let configuration = metadata
            .map_or(Ok(None), |metadata| {
                metadata.editors_linter_configuration(files)
            })
            .and_then(|configuration| {
                // a selector is only looked up once the settings are resolved
                if let Some(configuration) = &configuration {
                    Project::resolve(configuration.clone(), project_root, &Unchanged)?;
                }
                Ok(configuration)
            });
        Self(configuration.unwrap_or_else(|error| {
            tracing::warn!(
                "The editor's linter configuration is ignored, as it is invalid: {error:#}"
            );
            None
        }))
    }
}

impl ConfigurationTransformer for EditorsOptions {
    fn transform(&self, configuration: Configuration) -> Configuration {
        match &self.0 {
            Some(editors) => editors.clone().combine(configuration),
            None => configuration,
        }
    }
}

/// the settings ruff reads for a file in `directory`, from the configuration files of
/// `files`. a configuration file that can't be read or is invalid is passed over for the next,
/// as ruff falls back on the next configuration too. `transformer` is applied to the one that is
/// used, and to the defaults where there is none
fn resolve(
    files: &RecordedFiles,
    directory: &Path,
    project_root: &Path,
    user_config_directory: Option<&SystemPath>,
    transformer: &dyn ConfigurationTransformer,
) -> Project {
    if let Some(path) = find_settings_toml_in(files, directory).ok().flatten()
        && let Ok(project) = resolve_root_settings_in(
            files,
            project_root,
            &path,
            transformer,
            ConfigurationOrigin::Ancestor,
        )
    {
        return project;
    }
    // the user's own configuration resolves its paths against the current directory ruff runs
    // in, which the project root stands in for, and takes the target version the closest
    // `requires-python` there implies over its own
    if let Some(config_directory) = user_config_directory
        && let Some(path) = user_settings_toml_in(files, config_directory.as_std_path())
        && let Ok(project) = resolve_root_settings_in(
            files,
            project_root,
            &path,
            transformer,
            ConfigurationOrigin::UserSettings {
                fallback_directory: project_root,
            },
        )
    {
        return project;
    }
    let configuration = Configuration {
        target_version: find_fallback_target_version_in(files, directory).map(Into::into),
        ..Configuration::default()
    };
    Project::resolve(configuration, project_root, transformer)
        .unwrap_or_else(|_| Project::fallback(project_root))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use ruff_db::system::{SystemPathBuf, TestSystem};
    use ty_project::metadata::pyproject::ConfigurationNames;

    use super::IsortConfig;

    /// the line length ruff reads for `/project/main.py` of `system`
    fn line_length(system: &TestSystem) -> usize {
        line_length_read_by(system, ConfigurationNames::default())
    }

    /// [`line_length`], for a server that reads the configuration of `names`
    fn line_length_read_by(system: &TestSystem, names: ConfigurationNames) -> usize {
        IsortConfig::for_file(
            system,
            names,
            Path::new("/project/main.py"),
            Path::new("/project"),
        )
        .settings
        .line_length
        .value()
        .into()
    }

    fn system(files: &[(&str, &str)]) -> TestSystem {
        let system = TestSystem::default();
        system
            .memory_file_system()
            .write_files_all(files.iter().copied())
            .expect("files to be written");
        system
    }

    /// a configuration file `extend`s another: an edit to the other is seen
    #[test]
    fn edit_to_an_extended_file_is_seen() {
        let system = system(&[
            ("/project/main.py", ""),
            ("/project/ruff.toml", "extend = \"../base.toml\"\n"),
            ("/base.toml", "line-length = 40\n"),
        ]);
        assert_eq!(line_length(&system), 40);
        system
            .memory_file_system()
            .write_file("/base.toml", "line-length = 50\n")
            .expect("file to be written");
        assert_eq!(line_length(&system), 50);
    }

    /// a configuration file created where none was found is read
    #[test]
    fn configuration_created_later_is_read() {
        let system = system(&[("/project/main.py", "")]);
        assert_eq!(line_length(&system), 88);
        system
            .memory_file_system()
            .write_file("/project/ruff.toml", "line-length = 40\n")
            .expect("file to be written");
        assert_eq!(line_length(&system), 40);
    }

    /// the user's own configuration is read from the system's configuration directory
    #[test]
    fn user_configuration_from_the_system() {
        let system = system(&[
            ("/project/main.py", ""),
            ("/config/ruff/ruff.toml", "line-length = 60\n"),
        ]);
        assert_eq!(line_length(&system), 88);
        system
            .in_memory()
            .set_user_configuration_directory(Some(SystemPathBuf::from("/config")));
        assert_eq!(line_length(&system), 60);
    }

    /// basedpython's configuration is read in place of ruff's, with the override for the file, and
    /// an edit to it is seen
    #[test]
    fn basedpythons_configuration_is_read() {
        let system = system(&[
            ("/project/main.py", ""),
            ("/project/ruff.toml", "line-length = 40\n"),
        ]);
        assert_eq!(line_length(&system), 40);
        let write = |content: &str| {
            system
                .memory_file_system()
                .write_file("/project/basedpython.toml", content)
                .expect("file to be written");
        };
        write("line-length = 50\n");
        assert_eq!(line_length(&system), 50);
        write("line-length = 50\n[[overrides]]\ninclude = [\"main.py\"]\nline-length = 70\n");
        assert_eq!(line_length(&system), 70);
    }

    /// a mistake in basedpython's configuration does not make ruff's the one that is read
    #[test]
    fn invalid_configuration_of_basedpythons_is_not_replaced_by_ruffs() {
        let system = system(&[
            ("/project/main.py", ""),
            ("/project/ruff.toml", "line-length = 40\n"),
            (
                "/project/basedpython.toml",
                "line-length = 50\n[lint]\nselect = [\"NOPE\"]\n",
            ),
        ]);
        assert_eq!(line_length(&system), 88);
    }

    /// a server that runs as ty does not read basedpython's configuration
    #[test]
    fn basedpythons_configuration_is_not_read_as_ty() {
        let system = system(&[
            ("/project/main.py", ""),
            ("/project/ruff.toml", "line-length = 40\n"),
            ("/project/basedpython.toml", "line-length = 50\n"),
        ]);
        assert_eq!(line_length_read_by(&system, ConfigurationNames::Ty), 40);
        assert_eq!(line_length(&system), 50);
    }

    /// ruff's configuration, created where only the user's own of basedpython was found, is read
    #[test]
    fn ruffs_configuration_created_later_replaces_the_users() {
        let system = system(&[
            ("/project/main.py", ""),
            ("/config/basedpython/basedpython.toml", "line-length = 60\n"),
        ]);
        system
            .in_memory()
            .set_user_configuration_directory(Some(SystemPathBuf::from("/config")));
        assert_eq!(line_length(&system), 60);
        system
            .memory_file_system()
            .write_file("/project/ruff.toml", "line-length = 40\n")
            .expect("file to be written");
        assert_eq!(line_length(&system), 40);
    }

    /// `src` globs are matched against the system's files: a module in a matched directory is
    /// the project's own
    #[test]
    fn src_globs_match_the_systems_files() {
        let system = system(&[
            ("/project/main.py", ""),
            ("/project/ruff.toml", "src = [\"libs/*\"]\n"),
            ("/project/libs/one/shapes.py", ""),
            ("/project/libs/two/colours.py", ""),
        ]);
        let config = IsortConfig::for_file(
            &system,
            ConfigurationNames::default(),
            Path::new("/project/main.py"),
            Path::new("/project"),
        );
        assert_eq!(
            config.settings.src,
            [
                Path::new("/project/libs/one").to_path_buf(),
                Path::new("/project/libs/two").to_path_buf(),
            ]
        );
    }
}
