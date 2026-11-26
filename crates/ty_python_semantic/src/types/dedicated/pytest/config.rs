//! the parts of a project's pytest configuration that decide which plugins a session registers,
//! and what they do
//!
//! pytest reads its options from the first configuration file it finds walking up from the
//! paths it is given (`_pytest.config.findpaths.locate_config`). in `addopts`, `-p no:<name>`
//! blocks a plugin, `-p <name>` loads one, and `--disable-plugin-autoload` stops the `pytest11`
//! entry points from loading. pytest-asyncio's `asyncio_mode` says which asynchronous fixtures it
//! runs (see [`AsyncioMode`])
//!
//! the search starts from a test module's own directory, which is where pytest starts it when
//! the module is named on the command line. a run of a parent directory can find a different
//! file; that is the invocation's choice, not something the project's files record

use ruff_db::files::{File, system_path_to_file};
use ruff_db::source::source_text;
use ruff_db::system::{SystemPath, SystemPathBuf};
use rustc_hash::FxHashMap;
use ty_python_core::Program;

use crate::Db;

/// the configuration files pytest looks for in each directory, in its order of precedence
/// (`_pytest.config.findpaths.CONFIG_LOADERS_BY_NAME`)
const CONFIG_FILE_NAMES: [&str; 7] = [
    "pytest.toml",
    ".pytest.toml",
    "pytest.ini",
    ".pytest.ini",
    "pyproject.toml",
    "tox.ini",
    "setup.cfg",
];

/// one configuration pytest may use for a test module
#[derive(Debug, Eq, PartialEq)]
pub(super) struct PytestConfiguration<'db> {
    /// the directory holding the configuration file, `None` when no file holds pytest
    /// configuration. pytest loads no `conftest.py` above it
    pub(super) directory: Option<SystemPathBuf>,
    pub(super) controls: ConfiguredControls<'db>,
    pub(super) asyncio_mode: AsyncioMode,
    /// the options that decide what pytest collects, `None` when no configuration file gives any
    /// or the file cannot be read
    pub(super) options: Option<&'db ConfiguredOptions>,
}

impl PytestConfiguration<'_> {
    /// the configuration of a session no configuration file configures
    pub(super) fn default() -> Self {
        Self {
            directory: None,
            controls: ConfiguredControls::Default,
            asyncio_mode: AsyncioMode::Strict,
            options: None,
        }
    }
}

/// how a session's configuration controls plugin loading
#[derive(Debug, Eq, PartialEq)]
pub(super) enum ConfiguredControls<'db> {
    /// no configuration file controls it: every installed plugin loads
    Default,
    Read(&'db PluginControls),
    /// the configuration file cannot be read, which pytest itself refuses
    Unreadable,
}

/// the configurations pytest may use for a test module in `directory`, nearest first, and never
/// empty
///
/// the nearest is the one a run of the module itself finds. a run of a directory above it starts
/// its search there, and finds a configuration further out. a pytest that does not know native
/// toml configuration finds the one that follows it
pub(super) fn pytest_configurations<'db>(
    db: &'db dyn Db,
    directory: &SystemPath,
    project_root: Option<&SystemPath>,
) -> Vec<PytestConfiguration<'db>> {
    let mut configurations = Vec::new();
    let mut depends_on_version = false;
    // the nearest `pyproject.toml`, whether or not it holds pytest configuration
    let mut nearest_pyproject = None;
    for base in directory.ancestors() {
        for name in CONFIG_FILE_NAMES {
            let Ok(file) = system_path_to_file(db, base.join(name)) else {
                continue;
            };
            if name == "pyproject.toml" && nearest_pyproject.is_none() {
                nearest_pyproject = Some(base.to_path_buf());
            }
            let (controls, asyncio_mode, native_toml, options) = match pytest_config_file(db, file)
            {
                ConfigFile::NoPytestConfiguration => continue,
                ConfigFile::Readable {
                    controls,
                    asyncio_mode,
                    native_toml,
                    options,
                    ..
                } => (
                    ConfiguredControls::Read(controls),
                    *asyncio_mode,
                    *native_toml,
                    Some(options),
                ),
                ConfigFile::Unreadable => (
                    ConfiguredControls::Unreadable,
                    AsyncioMode::Unknown,
                    false,
                    None,
                ),
            };
            configurations.push(PytestConfiguration {
                directory: Some(base.to_path_buf()),
                controls,
                asyncio_mode,
                options,
            });
            // a pytest older than 9.0 looks past native toml configuration
            if !native_toml {
                depends_on_version = false;
                break;
            }
            depends_on_version = true;
        }
    }

    // a configuration below the project's root is not found by a run of the directories above it
    let is_below_root = configurations
        .last()
        .and_then(|configuration| configuration.directory.as_deref())
        .is_some_and(|outermost| {
            project_root.is_some_and(|root| outermost != root && outermost.starts_with(root))
        });
    if depends_on_version || is_below_root || configurations.is_empty() {
        // with no configuration file, pytest 8.1 and later take the nearest `pyproject.toml` for
        // one that configures nothing, whose directory bounds the conftests it loads, while an
        // earlier pytest bounds them by the invocation
        // (`_pytest.config.findpaths.locate_config`)
        if !is_below_root
            && let Some(pyproject) = nearest_pyproject
            && configurations
                .last()
                .is_none_or(|nearer: &PytestConfiguration| {
                    nearer
                        .directory
                        .as_ref()
                        .is_some_and(|nearer| pyproject.starts_with(nearer))
                })
        {
            configurations.push(PytestConfiguration {
                directory: Some(pyproject),
                controls: ConfiguredControls::Default,
                asyncio_mode: AsyncioMode::Strict,
                options: None,
            });
        }
        configurations.push(PytestConfiguration::default());
    }
    configurations
}

/// the outermost first-party root of `program` that holds `directory`
pub(super) fn project_root<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    directory: &SystemPath,
) -> Option<&'db SystemPath> {
    program
        .search_paths(db)
        .first_party_roots()
        .filter(|root| directory.starts_with(*root))
        .min_by_key(|root| root.components().count())
}

/// the option of pytest's configuration that pytest-django sets django up by
const DJANGO_SETTINGS_OPTION: &str = "DJANGO_SETTINGS_MODULE";

/// the option of pytest's configuration that pytest-asyncio reads its mode from
const ASYNCIO_MODE_OPTION: &str = "asyncio_mode";

/// the configuration a run of a test module alone uses
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NearestPytestConfiguration {
    /// the directory holding the configuration file
    pub directory: SystemPathBuf,
    /// whether it names the settings module django is set up with, which is an option of
    /// pytest-django's
    pub names_django_settings: bool,
}

/// the configuration pytest finds for a test module in `directory`, the first on the way up from
/// it, and `None` where no file holds any
pub fn nearest_pytest_configuration(
    db: &dyn Db,
    directory: &SystemPath,
) -> Option<NearestPytestConfiguration> {
    directory.ancestors().find_map(|base| {
        CONFIG_FILE_NAMES.iter().find_map(|name| {
            let file = system_path_to_file(db, base.join(name)).ok()?;
            let names_django_settings = match pytest_config_file(db, file) {
                ConfigFile::NoPytestConfiguration => return None,
                ConfigFile::Readable {
                    names_django_settings,
                    ..
                } => *names_django_settings,
                ConfigFile::Unreadable => false,
            };
            Some(NearestPytestConfiguration {
                directory: base.to_path_buf(),
                names_django_settings,
            })
        })
    })
}

/// what one configuration file says about pytest's plugins
#[derive(Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
enum ConfigFile {
    /// the file holds no pytest configuration, so pytest keeps looking past it
    NoPytestConfiguration,
    Readable {
        controls: PluginControls,
        asyncio_mode: AsyncioMode,
        /// whether the configuration is native toml, which pytest reads since 9.0
        native_toml: bool,
        /// whether it holds [`DJANGO_SETTINGS_OPTION`]
        names_django_settings: bool,
        options: ConfiguredOptions,
    },
    /// the file holds pytest configuration that cannot be read, which pytest itself refuses
    Unreadable,
}

impl ConfigFile {
    /// `asyncio_mode` is the value the file gives the option of that name, `None` when it gives
    /// none. `written` gives the value of a list option (see [`ConfiguredOptions`]), `None` when
    /// the file gives none, or `Err` for one pytest refuses
    fn readable(
        addopts: &[String],
        asyncio_mode: Option<AsyncioMode>,
        native_toml: bool,
        names_django_settings: bool,
        written: &WrittenOption<'_>,
    ) -> Self {
        let Ok(options) = ConfiguredOptions::read(addopts, written) else {
            return Self::Unreadable;
        };
        Self::Readable {
            controls: PluginControls::from_arguments(addopts),
            asyncio_mode: AsyncioMode::configured(addopts, asyncio_mode),
            native_toml,
            names_django_settings,
            options,
        }
    }
}

/// reads a list option of a configuration file by its name: `None` when the file does not give
/// it, `Err` when pytest refuses the value it gives
type WrittenOption<'a> = dyn Fn(&str) -> Result<Option<Vec<String>>, ()> + 'a;

/// the list options of pytest's configuration (of its type `args`) that decide what it collects,
/// and which fixtures every test uses
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize)]
pub(super) struct ConfiguredOptions {
    /// the patterns of the names of the files pytest collects tests from
    pub(super) python_files: ListOption,
    /// the prefixes or patterns of the names of the classes it collects tests from
    pub(super) python_classes: ListOption,
    /// the prefixes or patterns of the names of the functions it collects as tests
    pub(super) python_functions: ListOption,
    /// the patterns of the directories it does not look in for tests
    pub(super) norecursedirs: ListOption,
    /// the paths, or `glob` patterns of them, it looks in for tests when run from the directory of
    /// the configuration file with no path given
    pub(super) testpaths: ListOption,
    /// the fixtures every test uses, as if every test had a `usefixtures` mark of them
    pub(super) usefixtures: ListOption,
}

impl ConfiguredOptions {
    /// the options a configuration file gives, as `written` reads them, with the `-o` overrides
    /// of its `addopts`
    fn read(addopts: &[String], written: &WrittenOption<'_>) -> Result<Self, ()> {
        let overrides = ini_overrides(addopts);
        let option = |name: &str| -> Result<ListOption, ()> {
            let written = written(name)?;
            // whether `addopts` overrides the option cannot be read
            let Some(overrides) = &overrides else {
                return Ok(ListOption::Unknown);
            };
            let overridden = overrides
                .iter()
                .rev()
                .find(|(key, _)| key == name)
                .map(|(_, value)| shell_split(value));
            Ok(match (written, overridden) {
                (written, Some(overridden)) if overridden.is_none() || overridden != written => {
                    ListOption::Unknown
                }
                (Some(written), _) => {
                    ListOption::Given(written.into_iter().map(Box::from).collect())
                }
                (None, _) => ListOption::Default,
            })
        };
        Ok(Self {
            python_files: option("python_files")?,
            python_classes: option("python_classes")?,
            python_functions: option("python_functions")?,
            norecursedirs: option("norecursedirs")?,
            testpaths: option("testpaths")?,
            usefixtures: option("usefixtures")?,
        })
    }
}

/// the value of a list option of pytest's configuration
#[derive(Debug, Default, Clone, Eq, PartialEq, get_size2::GetSize)]
pub(super) enum ListOption {
    /// the configuration does not give it, so it has pytest's default
    #[default]
    Default,
    Given(Box<[Box<str>]>),
    /// an `-o` of `addopts` gives it another value, which applies from pytest 9.2 only, or
    /// whether one does cannot be read
    Unknown,
}

impl ListOption {
    /// the values, with `default` for an option the configuration does not give, or `None` when
    /// they are not known
    pub(super) fn values<'a>(&'a self, default: &'a [&'a str]) -> Option<Vec<&'a str>> {
        match self {
            Self::Default => Some(default.to_vec()),
            Self::Given(values) => Some(values.iter().map(AsRef::as_ref).collect()),
            Self::Unknown => None,
        }
    }
}

/// the `-o name=value` overrides `addopts` gives, in order, or `None` when they cannot be read
/// (see [`AsyncioMode::configured`])
fn ini_overrides(addopts: &[String]) -> Option<Vec<(String, String)>> {
    let mut overrides = Vec::new();
    let mut arguments = addopts.iter();
    while let Some(argument) = arguments.next() {
        let mut value_of = |attached: Option<&str>| {
            attached.map(str::to_owned).or_else(|| {
                arguments
                    .next()
                    .filter(|value| !value.starts_with('-'))
                    .cloned()
            })
        };
        let value = if argument == "--" {
            break;
        } else if argument == "--override-ini" {
            value_of(None)
        } else if let Some(value) = argument.strip_prefix("--override-ini=") {
            Some(value.to_owned())
        } else if let Some(flags) = argument.strip_prefix('-')
            && !flags.starts_with('-')
        {
            match short_override(flags) {
                ShortOverride::None => continue,
                ShortOverride::Value(attached) => value_of(attached),
                ShortOverride::Unknown => return None,
            }
        } else {
            continue;
        };
        let (key, value) = value?
            .split_once('=')
            .map(|(key, value)| (key.to_owned(), value.to_owned()))?;
        overrides.push((key, value));
    }
    Some(overrides)
}

/// which asynchronous fixtures pytest-asyncio runs, as `pytest_asyncio.plugin._get_asyncio_mode`
/// reads it: the `--asyncio-mode` option, else the `asyncio_mode` option of the configuration, else
/// `strict`
///
/// only the configuration file is read: an `--asyncio-mode` on the command line is the
/// invocation's choice, as a `-p` there is
#[derive(Debug, Clone, Copy, Eq, PartialEq, get_size2::GetSize)]
pub(super) enum AsyncioMode {
    /// it runs only the fixtures `pytest_asyncio.fixture` declares
    Strict,
    /// it runs every fixture whose function is a coroutine function or an asynchronous generator
    /// function
    Auto,
    /// the mode depends on pytest's version, cannot be read, or is one pytest-asyncio refuses
    Unknown,
}

impl AsyncioMode {
    fn from_value(value: &str) -> Self {
        match value {
            "strict" => Self::Strict,
            "auto" => Self::Auto,
            _ => Self::Unknown,
        }
    }

    /// reads `addopts` for the mode, `written` being the value the configuration file gives the
    /// `asyncio_mode` option
    ///
    /// pytest 9.2 applies an `-o asyncio_mode=...` in `addopts` to the configuration's options,
    /// while earlier versions apply only the command line's. a mode that differs between the two
    /// depends on pytest's version, which the configuration does not record
    fn configured(addopts: &[String], written: Option<Self>) -> Self {
        let mut option = None;
        let mut overridden = None;

        let mut arguments = addopts.iter();
        while let Some(argument) = arguments.next() {
            // the value of an option that takes one, given in the argument itself or as the next
            // argument, which cannot start with `-`. without one pytest refuses the arguments
            let mut value_of = |attached: Option<&str>| {
                attached.map(str::to_owned).or_else(|| {
                    arguments
                        .next()
                        .filter(|value| !value.starts_with('-'))
                        .cloned()
                })
            };
            let (is_override, value) = if argument == "--" {
                break;
            } else if argument == "--asyncio-mode" {
                (false, value_of(None))
            } else if let Some(value) = argument.strip_prefix("--asyncio-mode=") {
                (false, Some(value.to_owned()))
            } else if argument == "--override-ini" {
                (true, value_of(None))
            } else if let Some(value) = argument.strip_prefix("--override-ini=") {
                (true, Some(value.to_owned()))
            } else if let Some(flags) = argument.strip_prefix('-')
                && !flags.starts_with('-')
            {
                match short_override(flags) {
                    ShortOverride::None => continue,
                    ShortOverride::Value(attached) => (true, value_of(attached)),
                    ShortOverride::Unknown => return Self::Unknown,
                }
            } else {
                continue;
            };

            let Some(value) = value else {
                return Self::Unknown;
            };
            if is_override {
                // pytest refuses an override that is not `option=value`
                let Some((key, value)) = value.split_once('=') else {
                    return Self::Unknown;
                };
                if key == "asyncio_mode" {
                    overridden = Some(Self::from_value(value));
                }
            } else {
                option = Some(Self::from_value(&value));
            }
        }

        if let Some(option) = option {
            return option;
        }
        let without_override = written.unwrap_or(Self::Strict);
        match overridden {
            Some(overridden) if overridden != without_override => Self::Unknown,
            _ => without_override,
        }
    }
}

/// what one argument of short options, without its `-`, says about `-o`
enum ShortOverride<'a> {
    /// it holds no `-o`
    None,
    /// it ends in an `-o` with this value attached, or without one, which the next argument gives
    Value(Option<&'a str>),
    /// whether it holds one depends on the options a plugin adds
    Unknown,
}

/// reads an argument of short options as `argparse` does: options that take no value run together
/// until one that takes a value, which takes the rest of the argument
fn short_override(flags: &str) -> ShortOverride<'_> {
    for (index, flag) in flags.char_indices() {
        let rest = &flags[index + flag.len_utf8()..];
        match flag {
            'o' => return ShortOverride::Value(Some(rest).filter(|rest| !rest.is_empty())),
            // pytest's own options that take no value
            'h' | 'l' | 'q' | 's' | 'v' | 'V' | 'x' => {}
            // pytest's own options that take a value
            'c' | 'k' | 'm' | 'p' | 'r' | 'W' => return ShortOverride::None,
            // an option a plugin adds, which may take no value
            _ if rest.contains('o') => return ShortOverride::Unknown,
            _ => return ShortOverride::None,
        }
    }
    ShortOverride::None
}

/// how a session's `addopts` controls plugin loading
#[derive(Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct PluginControls {
    /// every `-p` argument, in order
    pub(super) arguments: Box<[PluginArgument]>,
    /// whether `--disable-plugin-autoload` stops the `pytest11` entry points from loading
    pub(super) disables_autoload: bool,
    /// how `--import-mode` has pytest import a `conftest.py` or test module, which decides where
    /// the plugins they name are found. `None` for a value pytest refuses
    pub(super) import_mode: Option<ImportMode>,
}

/// how pytest imports a `conftest.py` or test module (`_pytest.pathlib.ImportMode`)
#[derive(Debug, Clone, Copy, Eq, PartialEq, get_size2::GetSize)]
pub(super) enum ImportMode {
    /// puts the directory the module's packages start in first on `sys.path`
    Prepend,
    /// puts that directory last on `sys.path`
    Append,
    /// imports the module without changing `sys.path`
    Importlib,
}

impl ImportMode {
    fn from_value(value: &str) -> Option<Self> {
        match value {
            "prepend" => Some(Self::Prepend),
            "append" => Some(Self::Append),
            "importlib" => Some(Self::Importlib),
            _ => None,
        }
    }
}

impl PluginControls {
    /// reads `addopts` as `PytestPluginManager.consider_preparse` and pytest's argument parser do
    fn from_arguments(arguments: &[String]) -> Self {
        let mut plugin_arguments = Vec::new();
        let mut disables_autoload = false;
        let mut import_mode = Some(ImportMode::Prepend);
        let mut options_ended = false;

        let mut arguments = arguments.iter().peekable();
        while let Some(argument) = arguments.next() {
            if !options_ended {
                match argument.as_str() {
                    "--" => options_ended = true,
                    "--disable-plugin-autoload" => disables_autoload = true,
                    // pytest's parser takes no abbreviation of an option, refuses one that is
                    // not given a value (the next argument is not one when it is an option), and
                    // stops at the first value it refuses
                    "--import-mode" => {
                        let value = arguments.next_if(|value| !value.starts_with('-'));
                        import_mode =
                            import_mode.and(value.and_then(|value| ImportMode::from_value(value)));
                    }
                    argument => {
                        if let Some(value) = argument.strip_prefix("--import-mode=") {
                            import_mode = import_mode.and(ImportMode::from_value(value));
                        }
                    }
                }
            }

            // `consider_preparse` scans every argument, the ones after `--` too
            let value = if argument == "-p" {
                let Some(value) = arguments.next() else {
                    break;
                };
                value.as_str()
            } else if let Some(value) = argument.strip_prefix("-p") {
                value
            } else {
                continue;
            };
            let value = value.trim();
            plugin_arguments.push(match value.strip_prefix("no:") {
                Some(name) => PluginArgument::Block(Box::from(name)),
                None => PluginArgument::Load(Box::from(value)),
            });
        }

        Self {
            arguments: plugin_arguments.into_boxed_slice(),
            disables_autoload,
            import_mode,
        }
    }
}

/// one `-p` argument
#[derive(Debug, Eq, PartialEq, get_size2::GetSize)]
pub(super) enum PluginArgument {
    /// `-p no:<name>`
    Block(Box<str>),
    /// `-p <name>`
    Load(Box<str>),
}

/// reads the plugin controls of a candidate configuration file, by its name, as the loader
/// pytest picks for that name does
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn pytest_config_file(db: &dyn Db, file: File) -> ConfigFile {
    let Some(name) = file
        .path(db)
        .as_system_path()
        .and_then(SystemPath::file_name)
    else {
        return ConfigFile::NoPytestConfiguration;
    };
    let text = source_text(db, file);

    match name {
        "pytest.toml" | ".pytest.toml" => pytest_toml(&text),
        // these files are pytest's configuration even when they hold none
        "pytest.ini" | ".pytest.ini" => match ini_section(&text, "pytest") {
            ConfigFile::NoPytestConfiguration => {
                ConfigFile::readable(&[], None, false, false, &|_| Ok(None))
            }
            config => config,
        },
        "pyproject.toml" => pyproject_toml(&text),
        "tox.ini" => ini_section(&text, "pytest"),
        "setup.cfg" => match ini_section(&text, "tool:pytest") {
            // a `[pytest]` section there is a failure rather than ignored
            ConfigFile::NoPytestConfiguration => match ini_section(&text, "pytest") {
                ConfigFile::NoPytestConfiguration => ConfigFile::NoPytestConfiguration,
                _ => ConfigFile::Unreadable,
            },
            config => config,
        },
        _ => ConfigFile::NoPytestConfiguration,
    }
}

/// the configuration of an ini file's `section`
fn ini_section(text: &str, section: &str) -> ConfigFile {
    let Some(sections) = parse_ini(text) else {
        return ConfigFile::Unreadable;
    };
    let Some(section) = sections.get(section) else {
        return ConfigFile::NoPytestConfiguration;
    };
    let names_django_settings = section.contains_key(DJANGO_SETTINGS_OPTION);
    let asyncio_mode = section
        .get(ASYNCIO_MODE_OPTION)
        .map(|mode| AsyncioMode::from_value(mode));
    // an ini value of a list option is split as `shlex.split` does
    let written = |name: &str| {
        section
            .get(name)
            .map(|value| shell_split(value).ok_or(()))
            .transpose()
    };
    let Some(addopts) = section.get("addopts") else {
        return ConfigFile::readable(&[], asyncio_mode, false, names_django_settings, &written);
    };
    shell_split(addopts).map_or(ConfigFile::Unreadable, |addopts| {
        ConfigFile::readable(
            &addopts,
            asyncio_mode,
            false,
            names_django_settings,
            &written,
        )
    })
}

/// the configuration of a `pytest.toml`, which is pytest's even when it holds none
fn pytest_toml(text: &str) -> ConfigFile {
    let Ok(document) = text.parse::<toml::Table>() else {
        return ConfigFile::Unreadable;
    };
    match document.get("pytest") {
        Some(toml::Value::Table(options)) => native_toml_options(options),
        Some(_) => ConfigFile::Unreadable,
        // pytest refuses options written outside any table
        None if document.values().any(|value| !value.is_table()) => ConfigFile::Unreadable,
        None => ConfigFile::readable(&[], None, true, false, &|_| Ok(None)),
    }
}

/// the configuration of a `pyproject.toml`, from `[tool.pytest]` (native toml values) or
/// `[tool.pytest.ini_options]` (ini values)
fn pyproject_toml(text: &str) -> ConfigFile {
    let Ok(document) = text.parse::<toml::Table>() else {
        return ConfigFile::Unreadable;
    };
    let options = match document.get("tool").and_then(|tool| tool.get("pytest")) {
        None => return ConfigFile::NoPytestConfiguration,
        Some(toml::Value::Table(options)) => options,
        Some(_) => return ConfigFile::Unreadable,
    };
    let has_native_options = options.keys().any(|key| key != "ini_options");

    match options.get("ini_options") {
        // pytest refuses the two styles together
        Some(_) if has_native_options => ConfigFile::Unreadable,
        Some(toml::Value::Table(options)) => {
            let addopts = match options.get("addopts") {
                None => Some(Vec::new()),
                Some(toml::Value::String(addopts)) => shell_split(addopts),
                Some(toml::Value::Array(addopts)) => string_array(addopts),
                Some(_) => None,
            };
            // pytest reads an ini option of a `pyproject.toml` as a string, which it splits, or as
            // a list
            let written = |name: &str| match options.get(name) {
                None => Ok(None),
                Some(toml::Value::String(value)) => shell_split(value).map(Some).ok_or(()),
                Some(toml::Value::Array(values)) => string_array(values).map(Some).ok_or(()),
                Some(_) => Err(()),
            };
            addopts.map_or(ConfigFile::Unreadable, |addopts| {
                ConfigFile::readable(
                    &addopts,
                    toml_asyncio_mode(options),
                    false,
                    options.contains_key(DJANGO_SETTINGS_OPTION),
                    &written,
                )
            })
        }
        Some(_) => ConfigFile::Unreadable,
        None if has_native_options => native_toml_options(options),
        None => ConfigFile::NoPytestConfiguration,
    }
}

/// options read in pytest's toml mode, where `addopts` is a list of strings and nothing else
fn native_toml_options(options: &toml::Table) -> ConfigFile {
    let addopts = match options.get("addopts") {
        None => Some(Vec::new()),
        Some(toml::Value::Array(addopts)) => string_array(addopts),
        Some(_) => None,
    };
    // toml mode takes a list option only as a list of strings
    let written = |name: &str| match options.get(name) {
        None => Ok(None),
        Some(toml::Value::Array(values)) => string_array(values).map(Some).ok_or(()),
        Some(_) => Err(()),
    };
    addopts.map_or(ConfigFile::Unreadable, |addopts| {
        ConfigFile::readable(
            &addopts,
            toml_asyncio_mode(options),
            true,
            options.contains_key(DJANGO_SETTINGS_OPTION),
            &written,
        )
    })
}

/// the `asyncio_mode` a toml table of options gives, which pytest-asyncio refuses unless it is a
/// string
fn toml_asyncio_mode(options: &toml::Table) -> Option<AsyncioMode> {
    options.get(ASYNCIO_MODE_OPTION).map(|mode| {
        mode.as_str()
            .map_or(AsyncioMode::Unknown, AsyncioMode::from_value)
    })
}

fn string_array(values: &[toml::Value]) -> Option<Vec<String>> {
    values
        .iter()
        .map(|value| value.as_str().map(str::to_owned))
        .collect()
}

type IniSections<'a> = FxHashMap<&'a str, FxHashMap<&'a str, String>>;

fn finish_ini_value<'a>(
    sections: &mut IniSections<'a>,
    section: Option<&'a str>,
    value: Option<(&'a str, Vec<&'a str>)>,
) {
    if let (Some(section), Some((name, lines))) = (section, value) {
        sections
            .entry(section)
            .or_default()
            .insert(name, lines.join("\n"));
    }
}

/// the sections of an ini file, read as `iniconfig` reads it without stripping inline comments,
/// or `None` where `iniconfig` raises a parse error
fn parse_ini(text: &str) -> Option<IniSections<'_>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut sections = IniSections::default();
    let mut section: Option<&str> = None;
    let mut value: Option<(&str, Vec<&str>)> = None;

    for line in text.lines() {
        if line.trim_start().starts_with(['#', ';']) {
            continue;
        }
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }

        if line.starts_with('[') {
            let header = line.split(['#', ';']).next().unwrap_or_default().trim_end();
            if let Some(name) = header
                .strip_prefix('[')
                .and_then(|header| header.strip_suffix(']'))
            {
                finish_ini_value(&mut sections, section, value.take());
                if name.is_empty() || sections.contains_key(name) {
                    return None;
                }
                sections.insert(name, FxHashMap::default());
                section = Some(name);
                continue;
            }
            // a line opening with `[` that is not a header continues a value
            value.as_mut()?.1.push(line.trim());
        } else if line.starts_with(char::is_whitespace) {
            value.as_mut()?.1.push(line.trim());
        } else {
            let (name, data) = match line.split_once('=') {
                Some((name, data)) if !name.contains(':') => (name, data),
                _ => line.split_once(':')?,
            };
            finish_ini_value(&mut sections, section, value.take());
            let current = section?;
            let name = name.trim();
            if sections
                .get(current)
                .is_some_and(|names| names.contains_key(name))
            {
                return None;
            }
            let data = data.trim();
            value = Some((
                name,
                if data.is_empty() {
                    Vec::new()
                } else {
                    vec![data]
                },
            ));
        }
    }
    finish_ini_value(&mut sections, section, value);

    Some(sections)
}

/// splits `text` into words as python's `shlex.split` does, or `None` where it raises
fn shell_split(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = text.chars();

    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\r' | '\n' => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '\\' => {
                word.push(chars.next()?);
                in_word = true;
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        // inside double quotes a backslash escapes only `"` and itself
                        '\\' => {
                            let escaped = chars.next()?;
                            if !matches!(escaped, '"' | '\\') {
                                word.push('\\');
                            }
                            word.push(escaped);
                        }
                        c => word.push(c),
                    }
                }
            }
            c => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(word);
    }

    Some(words)
}

#[cfg(test)]
mod tests {
    use super::{
        AsyncioMode, ConfigFile, ConfiguredOptions, ImportMode, ListOption, PluginArgument,
        PluginControls, ini_section, parse_ini, pyproject_toml, pytest_toml, shell_split,
    };

    fn split(text: &str) -> Option<Vec<String>> {
        shell_split(text)
    }

    #[test]
    fn splits_like_shlex() {
        assert_eq!(
            split("-p no:django  -q\n--tb=short").unwrap(),
            ["-p", "no:django", "-q", "--tb=short"]
        );
        assert_eq!(
            split(r#"-k "a b" 'c d' e\ f"#).unwrap(),
            ["-k", "a b", "c d", "e f"]
        );
        assert_eq!(split(r#""a\"b\c""#).unwrap(), [r#"a"b\c"#]);
        assert_eq!(split("'' x").unwrap(), ["", "x"]);
        assert_eq!(
            split("# not a comment").unwrap(),
            ["#", "not", "a", "comment"]
        );
        assert_eq!(split("'unclosed"), None);
        assert_eq!(split("trailing\\"), None);
    }

    #[test]
    fn reads_plugin_arguments() {
        let controls = PluginControls::from_arguments(
            &[
                "-p",
                "no:django",
                "-pmock",
                "-p no:cacheprovider",
                "--disable-plugin-autoload",
                "-p",
            ]
            .map(str::to_owned),
        );
        assert_eq!(
            &*controls.arguments,
            [
                PluginArgument::Block("django".into()),
                PluginArgument::Load("mock".into()),
                PluginArgument::Block("cacheprovider".into()),
            ]
        );
        assert!(controls.disables_autoload);

        let controls =
            PluginControls::from_arguments(&["--", "--disable-plugin-autoload"].map(str::to_owned));
        assert!(!controls.disables_autoload);
    }

    #[test]
    fn reads_the_import_mode() {
        let import_mode = |arguments: &[&str]| {
            let arguments: Vec<String> = arguments
                .iter()
                .map(|&argument| argument.to_owned())
                .collect();
            PluginControls::from_arguments(&arguments).import_mode
        };
        assert_eq!(import_mode(&[]), Some(ImportMode::Prepend));
        assert_eq!(
            import_mode(&["--import-mode", "importlib"]),
            Some(ImportMode::Importlib)
        );
        assert_eq!(
            import_mode(&["--import-mode=importlib", "--import-mode=append"]),
            Some(ImportMode::Append)
        );
        assert_eq!(
            import_mode(&["--", "--import-mode=importlib"]),
            Some(ImportMode::Prepend)
        );
        assert_eq!(import_mode(&["--import-mode=other"]), None);
        assert_eq!(import_mode(&["--import-mode", "-q"]), None);
        assert_eq!(
            import_mode(&["--import-mode=other", "--import-mode=append"]),
            None
        );
    }

    #[test]
    fn reads_ini_like_iniconfig() {
        let sections = parse_ini(
            "# comment\n[pytest] ; trailing\naddopts =\n    -p no:django\n    -q\nother: x ; kept\n",
        )
        .unwrap();
        let pytest = &sections["pytest"];
        assert_eq!(pytest["addopts"], "-p no:django\n-q");
        assert_eq!(pytest["other"], "x ; kept");

        assert!(
            parse_ini("addopts = -q").is_none(),
            "a value outside any section"
        );
        assert!(parse_ini("[a]\n[a]").is_none(), "a duplicate section");
        assert!(parse_ini("[a]\nx = 1\nx = 2").is_none(), "a duplicate name");
        assert!(parse_ini("[a]\nnot a pair").is_none());
    }

    #[test]
    fn reads_pyproject_options() {
        let blocks_django = |native_toml| {
            ConfigFile::readable(
                &["-p".to_owned(), "no:django".to_owned()],
                None,
                native_toml,
                false,
                &|_| Ok(None),
            )
        };
        assert_eq!(
            pyproject_toml("[tool.pytest.ini_options]\naddopts = \"-p no:django\"\n"),
            blocks_django(false)
        );
        assert_eq!(
            pyproject_toml("[tool.pytest.ini_options]\naddopts = [\"-p\", \"no:django\"]\n"),
            blocks_django(false)
        );
        assert_eq!(
            pyproject_toml("[tool.pytest]\naddopts = [\"-p\", \"no:django\"]\n"),
            blocks_django(true)
        );
        // toml mode takes only a list
        assert_eq!(
            pyproject_toml("[tool.pytest]\naddopts = \"-q\"\n"),
            ConfigFile::Unreadable
        );
        assert_eq!(
            pyproject_toml("[tool.pytest]\nx = 1\n[tool.pytest.ini_options]\ny = \"\"\n"),
            ConfigFile::Unreadable
        );
        assert_eq!(
            pyproject_toml("[project]\nname = \"a\"\n"),
            ConfigFile::NoPytestConfiguration
        );
    }

    fn asyncio_mode(config: &ConfigFile) -> AsyncioMode {
        match config {
            ConfigFile::Readable { asyncio_mode, .. } => *asyncio_mode,
            _ => panic!("the configuration is readable"),
        }
    }

    #[test]
    fn reads_the_asyncio_mode_option() {
        let ini = |text: &str| asyncio_mode(&ini_section(text, "pytest"));
        assert_eq!(ini("[pytest]\n"), AsyncioMode::Strict);
        assert_eq!(ini("[pytest]\nasyncio_mode = auto\n"), AsyncioMode::Auto);
        assert_eq!(
            ini("[pytest]\nasyncio_mode = strict\n"),
            AsyncioMode::Strict
        );
        // iniconfig keeps an inline comment, which makes the value one pytest-asyncio refuses
        assert_eq!(
            ini("[pytest]\nasyncio_mode = auto # comment\n"),
            AsyncioMode::Unknown
        );
        assert_eq!(ini("[pytest]\nasyncio_mode = Auto\n"), AsyncioMode::Unknown);

        let pyproject = |text: &str| asyncio_mode(&pyproject_toml(text));
        assert_eq!(
            pyproject("[tool.pytest.ini_options]\nasyncio_mode = \"auto\"\n"),
            AsyncioMode::Auto
        );
        assert_eq!(
            pyproject("[tool.pytest.ini_options]\nasyncio_mode = true\n"),
            AsyncioMode::Unknown
        );
        assert_eq!(
            pyproject("[tool.pytest]\nasyncio_mode = \"auto\"\n"),
            AsyncioMode::Auto
        );
        assert_eq!(
            asyncio_mode(&pytest_toml("[pytest]\nasyncio_mode = 1\n")),
            AsyncioMode::Unknown
        );
    }

    #[test]
    fn reads_the_asyncio_mode_from_addopts() {
        let mode = |addopts: &[&str], written: Option<AsyncioMode>| {
            let addopts: Vec<String> = addopts
                .iter()
                .map(|&argument| argument.to_owned())
                .collect();
            AsyncioMode::configured(&addopts, written)
        };
        let auto = Some(AsyncioMode::Auto);
        let strict = Some(AsyncioMode::Strict);

        assert_eq!(mode(&["--asyncio-mode=auto"], None), AsyncioMode::Auto);
        assert_eq!(mode(&["--asyncio-mode", "auto"], strict), AsyncioMode::Auto);
        assert_eq!(
            mode(&["--asyncio-mode=auto", "--asyncio-mode=strict"], auto),
            AsyncioMode::Strict
        );
        assert_eq!(mode(&["--asyncio-mode", "-q"], None), AsyncioMode::Unknown);
        assert_eq!(mode(&["--asyncio-mode"], None), AsyncioMode::Unknown);
        assert_eq!(mode(&["--asyncio-mode=other"], None), AsyncioMode::Unknown);
        assert_eq!(
            mode(&["--", "--asyncio-mode=auto"], None),
            AsyncioMode::Strict
        );
        // the option outranks an override
        assert_eq!(
            mode(&["-o", "asyncio_mode=strict", "--asyncio-mode=auto"], None),
            AsyncioMode::Auto
        );

        // an override that agrees with the configuration's own value holds in every version
        assert_eq!(mode(&["-o", "asyncio_mode=auto"], auto), AsyncioMode::Auto);
        assert_eq!(mode(&["-oasyncio_mode=strict"], None), AsyncioMode::Strict);
        // one that changes it depends on pytest's version
        assert_eq!(
            mode(&["-o", "asyncio_mode=auto"], None),
            AsyncioMode::Unknown
        );
        assert_eq!(
            mode(&["--override-ini=asyncio_mode=strict"], auto),
            AsyncioMode::Unknown
        );
        assert_eq!(
            mode(&["--override-ini", "asyncio_mode=auto"], strict),
            AsyncioMode::Unknown
        );
        assert_eq!(mode(&["-o", "other=1"], auto), AsyncioMode::Auto);
        // pytest refuses an override that is not `option=value`
        assert_eq!(mode(&["-o", "asyncio_mode"], auto), AsyncioMode::Unknown);

        // short options run together
        assert_eq!(
            mode(&["-qo", "asyncio_mode=auto"], None),
            AsyncioMode::Unknown
        );
        assert_eq!(mode(&["-vvoasyncio_mode=auto"], auto), AsyncioMode::Auto);
        assert_eq!(
            mode(&["-Werror", "-ra", "-pno:foo"], auto),
            AsyncioMode::Auto
        );
        assert_eq!(mode(&["-Wignore"], auto), AsyncioMode::Auto);
        // an option a plugin adds may take no value, so what follows it may be an `-o`
        assert_eq!(
            mode(&["-zoasyncio_mode=strict"], auto),
            AsyncioMode::Unknown
        );
        assert_eq!(mode(&["-nauto"], strict), AsyncioMode::Unknown);
        assert_eq!(mode(&["-n", "auto"], auto), AsyncioMode::Auto);
    }

    fn options(config: &ConfigFile) -> &ConfiguredOptions {
        match config {
            ConfigFile::Readable { options, .. } => options,
            _ => panic!("the configuration is readable"),
        }
    }

    fn given(values: &[&str]) -> ListOption {
        ListOption::Given(values.iter().map(|&value| Box::from(value)).collect())
    }

    #[test]
    fn reads_list_options() {
        let ini = ini_section(
            "[pytest]\npython_files = check_*.py 'odd name.py'\nnorecursedirs =\n    skipped\n    .*\n",
            "pytest",
        );
        assert_eq!(
            options(&ini).python_files,
            given(&["check_*.py", "odd name.py"])
        );
        assert_eq!(options(&ini).norecursedirs, given(&["skipped", ".*"]));
        assert_eq!(options(&ini).python_classes, ListOption::Default);

        let pyproject = pyproject_toml(
            "[tool.pytest.ini_options]\npython_classes = \"Check Suite\"\nusefixtures = [\"a\", \"b\"]\n",
        );
        assert_eq!(
            options(&pyproject).python_classes,
            given(&["Check", "Suite"])
        );
        assert_eq!(options(&pyproject).usefixtures, given(&["a", "b"]));

        let native = pyproject_toml("[tool.pytest]\ntestpaths = [\"tests\"]\n");
        assert_eq!(options(&native).testpaths, given(&["tests"]));
        // toml mode takes a list option only as a list
        assert_eq!(
            pyproject_toml("[tool.pytest]\ntestpaths = \"tests\"\n"),
            ConfigFile::Unreadable
        );
        assert_eq!(
            pyproject_toml("[tool.pytest.ini_options]\npython_files = 1\n"),
            ConfigFile::Unreadable
        );
    }

    #[test]
    fn reads_list_options_overridden_in_addopts() {
        let pyproject = |text: &str| pyproject_toml(text);
        // an override that agrees with the configuration holds in every version
        assert_eq!(
            options(&pyproject(
                "[tool.pytest.ini_options]\naddopts = \"-o python_functions=check_*\"\npython_functions = \"check_*\"\n"
            ))
            .python_functions,
            given(&["check_*"])
        );
        // one that changes it applies from pytest 9.2 only
        assert_eq!(
            options(&pyproject(
                "[tool.pytest.ini_options]\naddopts = \"-o python_functions=check_*\"\n"
            ))
            .python_functions,
            ListOption::Unknown
        );
        assert_eq!(
            options(&pyproject(
                "[tool.pytest.ini_options]\naddopts = \"-o python_functions=check_*\"\n"
            ))
            .python_classes,
            ListOption::Default
        );
        // whether an argument a plugin adds holds an `-o` cannot be read
        assert_eq!(
            options(&pyproject(
                "[tool.pytest.ini_options]\naddopts = \"-zoother=1\"\n"
            ))
            .python_files,
            ListOption::Unknown
        );
    }
}
