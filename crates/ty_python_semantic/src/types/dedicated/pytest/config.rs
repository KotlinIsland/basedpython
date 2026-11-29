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
pub const PYTEST_CONFIG_FILE_NAMES: [&str; 7] = [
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
    pub(super) asyncio_mode: ConfiguredAsyncioMode,
    /// the options that decide what pytest collects, `None` when no configuration file gives any
    /// or the file cannot be read
    pub(super) options: Option<&'db ConfiguredOptions>,
    /// whether only a pytest older than 9.0 uses it, looking past native toml configuration
    pub(super) before_pytest_9: bool,
}

impl PytestConfiguration<'_> {
    /// the configuration of a session no configuration file configures
    pub(super) fn default() -> Self {
        Self {
            directory: None,
            controls: ConfiguredControls::Default,
            asyncio_mode: ConfiguredAsyncioMode::default(),
            options: None,
            before_pytest_9: false,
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
        for name in PYTEST_CONFIG_FILE_NAMES {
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
                    asyncio_mode.clone(),
                    *native_toml,
                    Some(&**options),
                ),
                ConfigFile::Unreadable => (
                    ConfiguredControls::Unreadable,
                    ConfiguredAsyncioMode::unknown(),
                    false,
                    None,
                ),
            };
            configurations.push(PytestConfiguration {
                directory: Some(base.to_path_buf()),
                controls,
                asyncio_mode,
                options,
                before_pytest_9: depends_on_version,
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
                asyncio_mode: ConfiguredAsyncioMode::default(),
                options: None,
                before_pytest_9: depends_on_version && !is_below_root,
            });
        }
        configurations.push(PytestConfiguration {
            before_pytest_9: depends_on_version && !is_below_root,
            ..PytestConfiguration::default()
        });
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
        PYTEST_CONFIG_FILE_NAMES.iter().find_map(|name| {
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
        asyncio_mode: ConfiguredAsyncioMode,
        /// whether the configuration is native toml, which pytest reads since 9.0
        native_toml: bool,
        /// whether it holds [`DJANGO_SETTINGS_OPTION`]
        names_django_settings: bool,
        options: Box<ConfiguredOptions>,
    },
    /// the file holds pytest configuration that cannot be read, which pytest itself refuses
    Unreadable,
}

impl ConfigFile {
    /// the configuration, with the options that decide the ids of parametrized cases and those
    /// pytest-asyncio's `pytest_configure` reads read through `scalar`, and its warning filters
    /// through `lines`, which reads an option of type `linelist`
    fn with_scalar_options(
        mut self,
        addopts: &[String],
        scalar: &WrittenScalar<'_>,
        lines: &WrittenOption<'_>,
    ) -> Self {
        if let Self::Readable { options, .. } = &mut self {
            let read = read_addopts(addopts);
            options.ids = IdOptions::read(addopts, &read.overrides, scalar);
            options.asyncio = AsyncioOptions::read(&read, scalar, lines);
        }
        self
    }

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
        let read = read_addopts(addopts);
        let Ok(options) = ConfiguredOptions::read(&read.overrides, written) else {
            return Self::Unreadable;
        };
        Self::Readable {
            controls: PluginControls::from_arguments(addopts),
            asyncio_mode: ConfiguredAsyncioMode {
                option: read.asyncio_mode,
                written: asyncio_mode,
                overrides: read
                    .overrides
                    .iter()
                    .filter(|adopt| adopt.may_override(ASYNCIO_MODE_OPTION))
                    .cloned()
                    .collect(),
            },
            native_toml,
            names_django_settings,
            options: Box::new(options),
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
    /// the options that decide the ids of the cases of a parametrized test
    pub(super) ids: IdOptions,
    /// the options pytest-asyncio's `pytest_configure` reads, and the warning filters
    pub(super) asyncio: AsyncioOptions,
}

impl ConfiguredOptions {
    /// the options a configuration file gives, as `written` reads them, with the arguments of its
    /// `addopts` that may override them
    fn read(overrides: &[Adopt], written: &WrittenOption<'_>) -> Result<Self, ()> {
        let option = |name: &str| -> Result<ListOption, ()> {
            Ok(ListOption {
                name: Box::from(name),
                written: written(name)?.map(|written| written.into_iter().map(Box::from).collect()),
                overrides: overrides
                    .iter()
                    .filter(|adopt| adopt.may_override(name))
                    .cloned()
                    .collect(),
            })
        };
        Ok(Self {
            python_files: option("python_files")?,
            python_classes: option("python_classes")?,
            python_functions: option("python_functions")?,
            norecursedirs: option("norecursedirs")?,
            testpaths: option("testpaths")?,
            usefixtures: option("usefixtures")?,
            ids: IdOptions::default(),
            asyncio: AsyncioOptions::default(),
        })
    }
}

/// a scalar option as a configuration file writes it
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize)]
pub(super) enum Scalar {
    /// a string, which is all an ini file holds
    Text(Box<str>),
    /// a toml string read in pytest's toml mode, which takes it for nothing but a string
    TomlString(Box<str>),
    /// a toml boolean
    Bool(bool),
}

/// reads a scalar option of a configuration file by its name: `None` when the file does not give
/// it, `Err` for a value of a type pytest refuses
type WrittenScalar<'a> = dyn Fn(&str) -> Result<Option<Scalar>, ()> + 'a;

/// a scalar option: what the configuration file writes, and whether an argument of its `addopts`
/// may override it
#[derive(Debug, Default, Clone, Eq, PartialEq, get_size2::GetSize)]
struct ScalarOption {
    written: Option<Scalar>,
    /// the file gives a value pytest refuses
    refused: bool,
    overridden: bool,
}

impl ScalarOption {
    fn read(name: &str, overrides: &[Adopt], scalar: &WrittenScalar<'_>) -> Self {
        let (written, refused) = match scalar(name) {
            Ok(written) => (written, false),
            Err(()) => (None, true),
        };
        Self {
            written,
            refused,
            overridden: overrides.iter().any(|adopt| adopt.may_override(name)),
        }
    }

    /// what the file writes, `Ok(None)` when it writes nothing, or `Err` when the value is not
    /// known: the file gives one pytest refuses, or `addopts` may override it
    fn value(&self) -> Result<Option<&Scalar>, ()> {
        if self.refused || self.overridden {
            return Err(());
        }
        Ok(self.written.as_ref())
    }

    /// the value of an option of type `bool`, `Ok(None)` when the file gives none, or `Err` when it
    /// is not known. an ini value is read as `_strtobool` does, a toml value in toml mode must be a
    /// boolean, and one in ini mode is read as its string
    fn boolean(&self) -> Result<Option<bool>, ()> {
        match self.value()? {
            None => Ok(None),
            Some(Scalar::Bool(value)) => Ok(Some(*value)),
            Some(Scalar::TomlString(_)) => Err(()),
            Some(Scalar::Text(text)) => match text.trim().to_lowercase().as_str() {
                "y" | "yes" | "t" | "true" | "on" | "1" => Ok(Some(true)),
                "n" | "no" | "f" | "false" | "off" | "0" => Ok(Some(false)),
                _ => Err(()),
            },
        }
    }

    /// the value of an option of type `string`, `Ok(None)` when the file gives none, or `Err` when
    /// it is not known
    fn string(&self) -> Result<Option<&str>, ()> {
        match self.value()? {
            None => Ok(None),
            Some(Scalar::Text(text) | Scalar::TomlString(text)) => Ok(Some(text)),
            Some(Scalar::Bool(_)) => Err(()),
        }
    }

    /// the value of an option of a string type, `default` when the file gives none, or `None`
    /// when it is not known
    fn text<'a>(&'a self, default: &'a str) -> Option<&'a str> {
        match self.value().ok()? {
            None => Some(default),
            Some(Scalar::Text(text) | Scalar::TomlString(text)) => Some(text),
            Some(Scalar::Bool(_)) => None,
        }
    }
}

/// the options of pytest's configuration that decide the ids `Metafunc.parametrize` gives the
/// cases of a parametrized test (`_pytest.python.IdMaker`), and whether it makes them
#[derive(Debug, Default, Clone, Eq, PartialEq, get_size2::GetSize)]
pub(super) struct IdOptions {
    /// `disable_test_id_escaping_and_forfeit_all_rights_to_community_support`
    escaping_disabled: ScalarOption,
    strict_parametrization_ids: ScalarOption,
    /// which `strict_parametrization_ids` falls back to
    strict: ScalarOption,
    parametrize_long_str_id_strategy: ScalarOption,
    empty_parameter_set_mark: ScalarOption,
}

/// what pytest makes of a `str` or `bytes` value longer than 100 characters, as an id it generates
/// (`parametrize_long_str_id_strategy`)
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) enum LongStringIds {
    /// the value, escaped
    Legacy,
    /// the argument's name and the parameter set's index
    Short,
    /// the value's sha256 digest
    Sha256,
    /// none: pytest fails the test's collection
    Disallow,
}

impl IdOptions {
    fn read(addopts: &[String], overrides: &[Adopt], scalar: &WrittenScalar<'_>) -> Self {
        let mut strict = ScalarOption::read("strict", overrides, scalar);
        // `--strict` sets the `strict` option, as `-o strict=true` does
        if addopts
            .iter()
            .take_while(|argument| *argument != "--")
            .any(|argument| argument == "--strict")
        {
            strict.overridden = true;
        }
        Self {
            escaping_disabled: ScalarOption::read(
                "disable_test_id_escaping_and_forfeit_all_rights_to_community_support",
                overrides,
                scalar,
            ),
            strict_parametrization_ids: ScalarOption::read(
                "strict_parametrization_ids",
                overrides,
                scalar,
            ),
            strict,
            parametrize_long_str_id_strategy: ScalarOption::read(
                "parametrize_long_str_id_strategy",
                overrides,
                scalar,
            ),
            empty_parameter_set_mark: ScalarOption::read(
                "empty_parameter_set_mark",
                overrides,
                scalar,
            ),
        }
    }

    /// whether pytest escapes the strings it puts in ids, `None` when that is not known
    pub(super) fn escapes(&self) -> Option<bool> {
        let disabled = self.escaping_disabled.boolean().ok()?;
        Some(disabled != Some(true))
    }

    /// whether pytest fails a parametrization that gives two parameter sets one id, rather than
    /// telling them apart, `None` when that is not known
    pub(super) fn refuses_duplicate_ids(&self) -> Option<bool> {
        match self.strict_parametrization_ids.boolean().ok()? {
            Some(strict) => Some(strict),
            None => Some(self.strict.boolean().ok()? == Some(true)),
        }
    }

    /// the option that has pytest fail a parametrization that gives two parameter sets one id:
    /// `strict_parametrization_ids`, or `strict`, which it falls back to, or `None` when neither
    /// does or that is not known
    pub(super) fn duplicate_ids_refused_by(&self) -> Option<&'static str> {
        match self.strict_parametrization_ids.boolean().ok()? {
            Some(true) => Some("strict_parametrization_ids"),
            Some(false) => None,
            None => (self.strict.boolean().ok()? == Some(true)).then_some("strict"),
        }
    }

    /// what pytest makes of a long `str` or `bytes` value as an id it generates, `None` when that
    /// is not known or the option holds a value pytest refuses
    pub(super) fn long_string_ids(&self) -> Option<LongStringIds> {
        match self.parametrize_long_str_id_strategy.text("short")? {
            "legacy" => Some(LongStringIds::Legacy),
            "short" => Some(LongStringIds::Short),
            "sha256" => Some(LongStringIds::Sha256),
            "disallow" => Some(LongStringIds::Disallow),
            _ => None,
        }
    }

    /// whether pytest fails the collection of a test parametrized with no parameter set, as
    /// `empty_parameter_set_mark = fail_at_collect` has it, `None` when that is not known
    pub(super) fn fails_empty_parametrization(&self) -> Option<bool> {
        match self.empty_parameter_set_mark.text("skip")? {
            "" | "skip" | "xfail" => Some(false),
            "fail_at_collect" => Some(true),
            _ => None,
        }
    }
}

/// the options pytest-asyncio's `pytest_configure` reads, and the warning filters pytest applies
/// while it configures its plugins and while it collects
#[derive(Debug, Default, Clone, Eq, PartialEq, get_size2::GetSize)]
pub(super) struct AsyncioOptions {
    /// `asyncio_default_fixture_loop_scope`, which has no default
    default_fixture_loop_scope: ScalarOption,
    /// `asyncio_default_test_loop_scope`, which defaults to `function`
    default_test_loop_scope: ScalarOption,
    pub(super) filters: WarningFilters,
}

/// the scopes `_pytest.scope.Scope` names, which pytest-asyncio takes for a loop scope
const LOOP_SCOPES: [&str; 5] = ["function", "class", "module", "package", "session"];

impl AsyncioOptions {
    fn read(read: &ReadAddopts, scalar: &WrittenScalar<'_>, lines: &WrittenOption<'_>) -> Self {
        Self {
            default_fixture_loop_scope: ScalarOption::read(
                "asyncio_default_fixture_loop_scope",
                &read.overrides,
                scalar,
            ),
            default_test_loop_scope: ScalarOption::read(
                "asyncio_default_test_loop_scope",
                &read.overrides,
                scalar,
            ),
            filters: WarningFilters {
                configured: match lines(FILTERWARNINGS_OPTION) {
                    _ if read
                        .overrides
                        .iter()
                        .any(|adopt| adopt.may_override(FILTERWARNINGS_OPTION)) =>
                    {
                        None
                    }
                    Ok(lines) => Some(
                        lines
                            .unwrap_or_default()
                            .into_iter()
                            .map(Box::from)
                            .collect(),
                    ),
                    Err(()) => None,
                },
                command_line: read
                    .warning_filters
                    .as_ref()
                    .map(|filters| filters.iter().map(|filter| Box::from(&**filter)).collect()),
            },
        }
    }

    /// whether pytest-asyncio's `pytest_configure` may abort the session, which then collects
    /// nothing: it refuses a default loop scope that is not a scope, beyond `fixture_scopes` for
    /// the fixtures' one, and warns of an unset default fixture loop scope with `unset`, which the
    /// warning filters may make an error. an option that is not known may be either
    pub(super) fn may_abort_configure(
        &self,
        fixture_scopes: &[&str],
        unset: &IssuedWarning,
    ) -> bool {
        let Ok(fixture_scope) = self.default_fixture_loop_scope.string() else {
            return true;
        };
        let refuses_fixture_scope = match fixture_scope {
            None => self.filters.may_raise(unset),
            Some(scope) => !LOOP_SCOPES.contains(&scope) && !fixture_scopes.contains(&scope),
        };
        refuses_fixture_scope
            || self.default_test_loop_scope.string().map_or(true, |scope| {
                scope.is_some_and(|scope| !LOOP_SCOPES.contains(&scope))
            })
    }
}

/// the option of pytest's configuration holding its warning filters
const FILTERWARNINGS_OPTION: &str = "filterwarnings";

/// the warning filters pytest applies while it configures its plugins and while it collects
/// (`Config._catch_configured_warnings`): the lines of `filterwarnings`, then the `-W` arguments of
/// `addopts`, each applied as `warnings.filterwarnings` applies it, so that a later one is matched
/// first. a filter of the interpreter's `-W` or of `PYTHONWARNINGS` is the invocation's choice, as
/// a `-p` on the command line is
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize)]
pub(super) struct WarningFilters {
    /// the lines of `filterwarnings`, `None` when pytest refuses its value or an `-o` of
    /// `addopts` may give it another
    configured: Option<Box<[Box<str>]>>,
    /// the values of the `-W` arguments, `None` when one is given no value, which pytest refuses
    command_line: Option<Box<[Box<str>]>>,
}

impl Default for WarningFilters {
    fn default() -> Self {
        Self {
            configured: Some(Box::default()),
            command_line: Some(Box::default()),
        }
    }
}

/// a warning pytest-asyncio issues, as the warning filters see it
pub(super) struct IssuedWarning<'a> {
    /// the names a filter's category may give the classes the warning is an instance of: those of
    /// `builtins`, and of `pytest` and `_pytest.warning_types` for pytest's own
    pub(super) categories: &'a [&'a str],
    /// the message, or as much of its start as is known
    pub(super) message: &'a str,
    /// whether `message` is the whole of it
    pub(super) message_complete: bool,
    /// the name of the module it is issued from, `None` when it is not known
    pub(super) module: Option<&'a str>,
}

/// whether a warning filter matches a warning
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FilterMatch {
    Certain,
    Maybe,
    No,
}

impl FilterMatch {
    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::No, _) | (_, Self::No) => Self::No,
            (Self::Certain, Self::Certain) => Self::Certain,
            _ => Self::Maybe,
        }
    }
}

/// a warning filter as `_pytest.config.parse_warning_filter` reads it
struct WarningFilter<'a> {
    error: bool,
    message: &'a str,
    category: &'a str,
    module: &'a str,
    lineno: &'a str,
    /// whether the filter is an `-W` argument, whose message and module pytest escapes, and whose
    /// module it matches whole
    escaped: bool,
}

/// the actions `warnings._getaction` takes a prefix of, in the order it tries them
const WARNING_ACTIONS: [&str; 7] = [
    "default", "always", "all", "ignore", "module", "once", "error",
];

/// the warning categories `builtins` holds
const BUILTIN_WARNINGS: [&str; 12] = [
    "Warning",
    "UserWarning",
    "DeprecationWarning",
    "PendingDeprecationWarning",
    "SyntaxWarning",
    "RuntimeWarning",
    "FutureWarning",
    "ImportWarning",
    "UnicodeWarning",
    "BytesWarning",
    "ResourceWarning",
    "EncodingWarning",
];

impl<'a> WarningFilter<'a> {
    /// the filter `arg` gives, `None` when pytest refuses it, which fails the session
    fn parse(arg: &'a str, escaped: bool) -> Option<Self> {
        let mut parts = arg.split(':').map(str::trim);
        let mut next = || parts.next().unwrap_or_default();
        let (action, message, category, module, lineno) = (next(), next(), next(), next(), next());
        if parts.next().is_some() {
            return None;
        }
        let action = if action.is_empty() {
            "default"
        } else {
            WARNING_ACTIONS
                .into_iter()
                .find(|known| known.starts_with(action))?
        };
        if !lineno.is_empty() && !lineno.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        Some(Self {
            error: action == "error",
            message,
            category,
            module,
            lineno,
            escaped,
        })
    }

    /// whether the filter matches `warning`, `None` when pytest refuses its category
    fn matches(&self, warning: &IssuedWarning) -> Option<FilterMatch> {
        let category = match self.category.rsplit_once('.') {
            None if self.category.is_empty() => FilterMatch::Certain,
            None | Some(("builtins", _)) => {
                let name = self.category.trim_start_matches("builtins.");
                if !BUILTIN_WARNINGS.contains(&name) {
                    return None;
                }
                if warning.categories.contains(&name) {
                    FilterMatch::Certain
                } else {
                    FilterMatch::No
                }
            }
            Some(_) if warning.categories.contains(&self.category) => FilterMatch::Certain,
            Some(_) => FilterMatch::Maybe,
        };
        let message = if self.message.is_empty() {
            FilterMatch::Certain
        } else if !self.escaped && !is_literal_pattern(self.message) || !self.message.is_ascii() {
            FilterMatch::Maybe
        } else {
            let pattern = self.message.to_ascii_lowercase();
            let message = warning.message.to_ascii_lowercase();
            if message.starts_with(&pattern) {
                FilterMatch::Certain
            } else if !warning.message_complete && pattern.starts_with(&message) {
                FilterMatch::Maybe
            } else {
                FilterMatch::No
            }
        };
        let module = match (self.module, warning.module) {
            ("", _) => FilterMatch::Certain,
            (_, None) => FilterMatch::Maybe,
            (pattern, Some(module)) if self.escaped => {
                if pattern == module {
                    FilterMatch::Certain
                } else {
                    FilterMatch::No
                }
            }
            (pattern, Some(module)) => module_pattern_matches(pattern, module),
        };
        let lineno = if self.lineno.trim_start_matches('0').is_empty() {
            FilterMatch::Certain
        } else {
            FilterMatch::Maybe
        };
        Some(category.and(message).and(module).and(lineno))
    }
}

/// whether `pattern` holds none of the characters a regular expression gives a meaning
fn is_literal_pattern(pattern: &str) -> bool {
    !pattern.contains([
        '\\', '.', '^', '$', '*', '+', '?', '{', '}', '[', ']', '|', '(', ')',
    ])
}

/// whether the regular expression `pattern` of a filter's module, which `re.match` matches at the
/// start of the module's name, matches `module`: read where it is made of letters, digits, `_`
/// and `.`, which matches any character
fn module_pattern_matches(pattern: &str, module: &str) -> FilterMatch {
    if !pattern
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.'))
    {
        return FilterMatch::Maybe;
    }
    let matches = pattern.len() <= module.len()
        && pattern
            .bytes()
            .zip(module.bytes())
            .all(|(pattern, module)| pattern == b'.' || pattern == module);
    if matches {
        FilterMatch::Certain
    } else {
        FilterMatch::No
    }
}

impl WarningFilters {
    /// whether the filters may make `warning` an error. the filter matched first decides; one
    /// that may or may not match decides nothing, unless it makes the warning an error. a filter
    /// pytest refuses fails the session, and one of a category whose module may not import has
    /// pytest issue a warning while it applies the filters, which an earlier one may make an error
    pub(super) fn may_raise(&self, warning: &IssuedWarning) -> bool {
        let (Some(configured), Some(command_line)) = (&self.configured, &self.command_line) else {
            return true;
        };
        let mut filters = Vec::with_capacity(configured.len() + command_line.len());
        for (arg, escaped) in configured
            .iter()
            .map(|arg| (arg, false))
            .chain(command_line.iter().map(|arg| (arg, true)))
        {
            let Some(filter) = WarningFilter::parse(arg, escaped) else {
                return true;
            };
            filters.push(filter);
        }
        let may_fail_import = filters.iter().any(|filter| {
            filter.category.rsplit_once('.').is_some_and(|(module, _)| {
                !matches!(module, "builtins" | "pytest" | "_pytest.warning_types")
            })
        });
        if may_fail_import && filters.iter().any(|filter| filter.error) {
            return true;
        }
        for filter in filters.iter().rev() {
            match filter.matches(warning) {
                None => return true,
                Some(FilterMatch::No) => {}
                Some(_) if filter.error => return true,
                Some(FilterMatch::Certain) => return false,
                Some(FilterMatch::Maybe) => {}
            }
        }
        false
    }
}

/// a list option of pytest's configuration: what the configuration file writes, and the arguments
/// of its `addopts` that may override it
#[derive(Debug, Default, Clone, Eq, PartialEq, get_size2::GetSize)]
pub(super) struct ListOption {
    name: Box<str>,
    /// `None` when the file does not give it, so it has pytest's default
    written: Option<Box<[Box<str>]>>,
    overrides: Box<[Adopt]>,
}

impl ListOption {
    /// every value the option may have: the one the file gives, or `default`, and the one an `-o`
    /// of `addopts` gives it, which applies from pytest 9.2 only. `None` when whether one does
    /// cannot be read
    pub(super) fn candidates(&self, default: &[&str]) -> Option<Vec<Vec<String>>> {
        let values: Vec<String> = match &self.written {
            Some(written) => written.iter().map(ToString::to_string).collect(),
            None => default.iter().map(ToString::to_string).collect(),
        };
        let mut candidates = vec![values];
        if let Some(overridden) = last_override(&self.overrides, &self.name).ok()? {
            let overridden = shell_split(&overridden)?;
            if !candidates.contains(&overridden) {
                candidates.push(overridden);
            }
        }
        Some(candidates)
    }

    /// the values, with `default` for an option the file does not give, or `None` when they are
    /// not known: an `-o` of `addopts` gives it other values, which apply from pytest 9.2 only, or
    /// whether one does cannot be read
    pub(super) fn values<'a>(&'a self, default: &'a [&'a str]) -> Option<Vec<&'a str>> {
        let values: Vec<&str> = match &self.written {
            Some(written) => written.iter().map(AsRef::as_ref).collect(),
            None => default.to_vec(),
        };
        match last_override(&self.overrides, &self.name).ok()? {
            Some(overridden) if shell_split(&overridden)? != values => None,
            _ => Some(values),
        }
    }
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
}

/// pytest-asyncio's mode as a configuration file gives it
#[derive(Debug, Default, Clone, Eq, PartialEq, get_size2::GetSize)]
pub(super) struct ConfiguredAsyncioMode {
    /// the last `--asyncio-mode` of `addopts`, which outranks the configuration
    option: Option<AsyncioMode>,
    /// the value the file gives the `asyncio_mode` option, `None` when it gives none
    written: Option<AsyncioMode>,
    /// the arguments of `addopts` that may override the option
    overrides: Box<[Adopt]>,
}

impl ConfiguredAsyncioMode {
    /// the mode of a configuration that cannot be read
    fn unknown() -> Self {
        Self {
            option: Some(AsyncioMode::Unknown),
            ..Self::default()
        }
    }

    /// the mode
    ///
    /// pytest 9.2 applies an `-o asyncio_mode=...` in `addopts` to the configuration's options,
    /// while earlier versions apply only the command line's. a mode that differs between the two
    /// depends on pytest's version, which the configuration does not record
    pub(super) fn mode(&self) -> AsyncioMode {
        if let Some(option) = self.option {
            return option;
        }
        let without_override = self.written.unwrap_or(AsyncioMode::Strict);
        match last_override(&self.overrides, ASYNCIO_MODE_OPTION) {
            Err(()) => AsyncioMode::Unknown,
            Ok(Some(overridden)) if AsyncioMode::from_value(&overridden) != without_override => {
                AsyncioMode::Unknown
            }
            Ok(_) => without_override,
        }
    }
}

/// what `addopts` gives that may change an option of the configuration
struct ReadAddopts {
    /// the last `--asyncio-mode`, `Some(AsyncioMode::Unknown)` for one given no value
    asyncio_mode: Option<AsyncioMode>,
    /// the arguments that may override an option of the configuration, in order
    overrides: Vec<Adopt>,
    /// the values of the `-W` arguments, in order, `None` when one is given no value
    warning_filters: Option<Vec<String>>,
}

/// an argument of `addopts` that may override an option of the configuration with `-o`
#[derive(Debug, Clone, Eq, PartialEq, get_size2::GetSize)]
enum Adopt {
    /// `-o name=value`, `--override-ini=name=value` or the like
    Override(Box<str>, Box<str>),
    /// an override pytest refuses: given no value, or not `name=value`, or an argument its parser
    /// refuses
    Refused,
}

impl Adopt {
    fn may_override(&self, name: &str) -> bool {
        match self {
            Self::Override(key, _) => &**key == name,
            Self::Refused => true,
        }
    }
}

/// the value the last of `overrides` that overrides the option `name` gives it, `None` when none
/// does, or `Err` when that cannot be read
fn last_override(overrides: &[Adopt], name: &str) -> Result<Option<String>, ()> {
    let mut last = None;
    for adopt in overrides {
        match adopt {
            Adopt::Override(key, value) if &**key == name => last = Some(value.to_string()),
            Adopt::Override(..) => {}
            Adopt::Refused => return Err(()),
        }
    }
    Ok(last)
}

impl ReadAddopts {
    fn add_warning_filter(&mut self, value: Option<String>) {
        match value {
            Some(value) => {
                if let Some(filters) = &mut self.warning_filters {
                    filters.push(value);
                }
            }
            None => self.warning_filters = None,
        }
    }
}

/// reads `addopts` for what may change the configuration's options
fn read_addopts(addopts: &[String]) -> ReadAddopts {
    let mut read = ReadAddopts {
        asyncio_mode: None,
        overrides: Vec::new(),
        warning_filters: Some(Vec::new()),
    };
    let mut arguments = addopts.iter().peekable();
    while let Some(argument) = arguments.next() {
        // the value of an option that takes one, given in the argument itself or as the next
        // argument, which cannot start with `-`. without one pytest refuses the arguments
        let mut value_of = |attached: Option<&str>| {
            attached
                .map(str::to_owned)
                .or_else(|| arguments.next_if(|value| !value.starts_with('-')).cloned())
        };
        let value = if argument == "--" {
            break;
        } else if argument == "--asyncio-mode" || argument.starts_with("--asyncio-mode=") {
            let value = value_of(argument.strip_prefix("--asyncio-mode="));
            read.asyncio_mode = Some(value.map_or(AsyncioMode::Unknown, |value| {
                AsyncioMode::from_value(&value)
            }));
            continue;
        } else if argument == "--pythonwarnings" || argument.starts_with("--pythonwarnings=") {
            let value = value_of(argument.strip_prefix("--pythonwarnings="));
            read.add_warning_filter(value);
            continue;
        } else if argument == "--override-ini" {
            value_of(None)
        } else if let Some(value) = argument.strip_prefix("--override-ini=") {
            Some(value.to_owned())
        } else if let Some(flags) = argument.strip_prefix('-')
            && !flags.starts_with('-')
        {
            match short_cluster(flags) {
                ShortCluster::Value('o', attached) => value_of(attached),
                ShortCluster::Value('W', attached) => {
                    let value = value_of(attached);
                    read.add_warning_filter(value);
                    continue;
                }
                ShortCluster::Value(..) | ShortCluster::NoValue | ShortCluster::Unknown(_) => {
                    continue;
                }
            }
        } else {
            continue;
        };
        // pytest refuses an override that is not `option=value`
        read.overrides.push(
            match value.as_deref().and_then(|value| value.split_once('=')) {
                Some((key, value)) => Adopt::Override(Box::from(key), Box::from(value)),
                None => Adopt::Refused,
            },
        );
    }
    read
}

/// what an argument of short options, without its `-`, holds, read by pytest's own options
enum ShortCluster<'a> {
    /// options that take no value
    NoValue,
    /// options that take no value, then this one, which takes the rest of the argument, or the
    /// next argument when nothing is left
    Value(char, Option<&'a str>),
    /// options that take no value, then one pytest's own options do not hold, and this rest
    Unknown(&'a str),
}

/// whether `rest`, a run of short options from one pytest's own options do not hold, may hold a
/// `-m` or a `-k`: the option may take no value, and leave what follows to be read on
fn may_hold_selection(rest: &str) -> bool {
    let mut characters = rest.chars();
    characters.next();
    match short_cluster(characters.as_str()) {
        ShortCluster::Value(option, _) => matches!(option, 'm' | 'k'),
        ShortCluster::NoValue => false,
        ShortCluster::Unknown(rest) => may_hold_selection(rest),
    }
}

/// reads an argument of short options as `argparse` does: options that take no value run
/// together until one that takes a value, which takes the rest of the argument, `-o=value` as
/// `-o value`
fn short_cluster(flags: &str) -> ShortCluster<'_> {
    for (index, flag) in flags.char_indices() {
        let rest = &flags[index + flag.len_utf8()..];
        match flag {
            // pytest's own options (`_pytest.helpconfig`, `_pytest.terminal`, `_pytest.capture`,
            // `_pytest.main` and `_pytest.mark`)
            'h' | 'l' | 'q' | 's' | 'v' | 'V' | 'x' => {}
            'c' | 'k' | 'm' | 'o' | 'p' | 'r' | 'W' => {
                let rest = rest.strip_prefix('=').unwrap_or(rest);
                return ShortCluster::Value(flag, Some(rest).filter(|rest| !rest.is_empty()));
            }
            _ => return ShortCluster::Unknown(&flags[index..]),
        }
    }
    ShortCluster::NoValue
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
    /// what `--ignore`, `--ignore-glob` and `--deselect` leave out of a run, or `None` when one of
    /// them is given no value
    pub(super) left_out: Option<Box<[LeftOut]>>,
    /// the last `-m` expression, which deselects the tests whose marks it does not match
    pub(super) mark_expression: Option<Selection>,
    /// the last `-k` expression, which deselects the tests whose names and marks it does not match
    pub(super) keyword_expression: Option<Selection>,
    /// whether `--collect-only`, or `--co`, has the run collect the tests and run none
    pub(super) collect_only: bool,
    /// the arguments that are no option or value of one, which pytest collects in place of
    /// `testpaths`
    pub(super) positional: Box<[Positional]>,
}

/// an argument of `addopts` that may be a path or node id pytest collects
#[derive(Debug, Eq, PartialEq, get_size2::GetSize)]
pub(super) struct Positional {
    pub(super) argument: Box<str>,
    /// `false` when it follows an option whose taking a value is not known, which may take it
    pub(super) certain: bool,
    /// the option pytest's own options do not hold that comes before it, by its name, and how many
    /// arguments that are no option come between them. the plugins that declare the option may
    /// give how many values it takes
    pub(super) follows: Option<(Box<str>, usize)>,
}

/// the expression of a `-m` or `-k` option
#[derive(Debug, Eq, PartialEq, get_size2::GetSize)]
pub(super) enum Selection {
    Expression(Box<str>),
    /// the option is given no value, which pytest refuses, or whether it is given cannot be read
    Missing,
}

impl Selection {
    fn of(value: Option<&str>) -> Self {
        value.map_or(Self::Missing, |value| Self::Expression(Box::from(value)))
    }
}

/// what an option of `addopts` leaves out of a run, by a path relative to the directory pytest is
/// run from
#[derive(Debug, Eq, PartialEq, get_size2::GetSize)]
pub(super) enum LeftOut {
    /// `--ignore`: the file or directory at the path
    Path(Box<str>),
    /// `--ignore-glob`: what the `fnmatch` pattern matches
    Glob(Box<str>),
    /// `--deselect`: the tests whose node ids start with the node id
    NodeId(Box<str>),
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
        let mut left_out = Some(Vec::new());
        let mut mark_expression = None;
        let mut keyword_expression = None;
        let mut collect_only = false;
        let mut options_ended = false;
        let mut positional = Vec::new();
        // the option pytest's own options do not hold that the arguments read follow, by its name
        // when that can be read, and how many arguments that are no option have followed it
        let mut unknown_option: Option<(Option<Box<str>>, usize)> = None;

        let mut arguments = arguments.iter().peekable();
        while let Some(argument) = arguments.next() {
            // the value of an option is taken where the option is read, so what is left is no
            // option's, unless it follows one whose taking a value is not known
            if options_ended || !argument.starts_with('-') {
                let follows =
                    unknown_option
                        .as_mut()
                        .filter(|_| !options_ended)
                        .map(|(option, count)| {
                            *count += 1;
                            (option.clone(), *count - 1)
                        });
                positional.push(Positional {
                    argument: Box::from(argument.as_str()),
                    certain: follows.as_ref().is_none_or(|(_, count)| *count > 0),
                    follows: follows.and_then(|(option, count)| Some((option?, count))),
                });
            } else {
                unknown_option = None;
            }
            if !options_ended {
                match argument.as_str() {
                    "--" => options_ended = true,
                    "--disable-plugin-autoload" => disables_autoload = true,
                    "--collect-only" | "--co" => collect_only = true,
                    // pytest's parser takes no abbreviation of an option, refuses one that is
                    // not given a value (the next argument is not one when it is an option), and
                    // stops at the first value it refuses
                    "--import-mode" => {
                        let value = arguments.next_if(|value| !value.starts_with('-'));
                        import_mode =
                            import_mode.and(value.and_then(|value| ImportMode::from_value(value)));
                    }
                    option @ ("--ignore" | "--ignore-glob" | "--deselect") => {
                        let value = arguments.next_if(|value| !value.starts_with('-'));
                        match (value, &mut left_out) {
                            (Some(value), Some(left_out)) => {
                                left_out.push(LeftOut::of(option, value));
                            }
                            _ => left_out = None,
                        }
                    }
                    // the final parse knows the options plugins add, so what follows one it does
                    // not know here may be an `-m` or a `-k`
                    argument
                        if let Some(flags) = argument.strip_prefix('-')
                            && !flags.starts_with('-') =>
                    {
                        match short_cluster(flags) {
                            ShortCluster::Value(option @ ('m' | 'k'), attached) => {
                                let value = Selection::of(attached.or_else(|| {
                                    arguments
                                        .next_if(|value| !value.starts_with('-'))
                                        .map(String::as_str)
                                }));
                                if option == 'm' {
                                    mark_expression = Some(value);
                                } else {
                                    keyword_expression = Some(value);
                                }
                            }
                            // an option a plugin adds may take the rest as its value, or take none
                            // and leave the rest to be read on
                            ShortCluster::Unknown(rest) if may_hold_selection(rest) => {
                                mark_expression = Some(Selection::Missing);
                            }
                            // `-p`'s value is read below
                            ShortCluster::Value('p', _) => {}
                            ShortCluster::Value(_, None) => {
                                arguments.next_if(|value| !value.starts_with('-'));
                            }
                            ShortCluster::Unknown(rest) => {
                                let mut characters = rest.chars();
                                let name = characters
                                    .next()
                                    .filter(|_| characters.as_str().is_empty())
                                    .map(|flag| Box::from(format!("-{flag}")));
                                unknown_option = Some((name, 0));
                            }
                            ShortCluster::Value(..) | ShortCluster::NoValue => {}
                        }
                    }
                    argument => {
                        // an option pytest's own do not hold may take the next argument
                        if argument.starts_with("--") && !argument.contains('=') {
                            unknown_option = Some((Some(Box::from(argument)), 0));
                        }
                        if let Some(value) = argument.strip_prefix("--import-mode=") {
                            import_mode = import_mode.and(ImportMode::from_value(value));
                        }
                        for option in ["--ignore", "--ignore-glob", "--deselect"] {
                            if let Some(value) = argument
                                .strip_prefix(option)
                                .and_then(|rest| rest.strip_prefix('='))
                                && let Some(left_out) = &mut left_out
                            {
                                left_out.push(LeftOut::of(option, value));
                            }
                        }
                    }
                }
            }

            // `consider_preparse` scans every argument, the ones after `--` too
            let value = if argument == "-p" {
                let Some(value) = arguments.next() else {
                    break;
                };
                if options_ended {
                    // past `--` it is a path as well
                    positional.push(Positional {
                        argument: Box::from(value.as_str()),
                        certain: true,
                        follows: None,
                    });
                }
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
            left_out: left_out.map(Vec::into_boxed_slice),
            mark_expression,
            keyword_expression,
            collect_only,
            positional: positional.into_boxed_slice(),
        }
    }
}

impl LeftOut {
    fn of(option: &str, value: &str) -> Self {
        let value = Box::from(value);
        match option {
            "--ignore" => Self::Path(value),
            "--ignore-glob" => Self::Glob(value),
            _ => Self::NodeId(value),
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
    let scalar = |name: &str| {
        Ok(section
            .get(name)
            .map(|value| Scalar::Text(value.as_str().into())))
    };
    // an ini value of a `linelist` option is split at its lines
    let lines = |name: &str| Ok(section.get(name).map(|value| linelist(value)));
    let Some(addopts) = section.get("addopts") else {
        return ConfigFile::readable(&[], asyncio_mode, false, names_django_settings, &written)
            .with_scalar_options(&[], &scalar, &lines);
    };
    shell_split(addopts).map_or(ConfigFile::Unreadable, |addopts| {
        ConfigFile::readable(
            &addopts,
            asyncio_mode,
            false,
            names_django_settings,
            &written,
        )
        .with_scalar_options(&addopts, &scalar, &lines)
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
            // a scalar that is not a string is read as its `str`, which for a boolean `True`
            // or `False` reads back as one
            let scalar = |name: &str| match options.get(name) {
                None => Ok(None),
                Some(toml::Value::String(value)) => Ok(Some(Scalar::Text(value.as_str().into()))),
                Some(toml::Value::Boolean(value)) => Ok(Some(Scalar::Bool(*value))),
                Some(_) => Err(()),
            };
            // and a `linelist` one as a string, which it splits at its lines, or as a list
            let lines = |name: &str| match options.get(name) {
                None => Ok(None),
                Some(toml::Value::String(value)) => Ok(Some(linelist(value))),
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
                .with_scalar_options(&addopts, &scalar, &lines)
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
    let scalar = |name: &str| match options.get(name) {
        None => Ok(None),
        Some(toml::Value::String(value)) => Ok(Some(Scalar::TomlString(value.as_str().into()))),
        Some(toml::Value::Boolean(value)) => Ok(Some(Scalar::Bool(*value))),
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
        .with_scalar_options(&addopts, &scalar, &written)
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

/// the lines of the value of a `linelist` option, stripped, those left empty left out
fn linelist(value: &str) -> Vec<String> {
    value
        .split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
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
        AsyncioMode, ConfigFile, ConfiguredOptions, ImportMode, IssuedWarning, ListOption,
        PluginArgument, PluginControls, WarningFilters, ini_section, parse_ini, pyproject_toml,
        pytest_toml, shell_split,
    };

    /// whether the filters of `filterwarnings`, then of `-W`, may make an error of a
    /// `PytestDeprecationWarning` issued from `pytest_asyncio.plugin`
    fn raises(configured: &[&str], command_line: &[&str]) -> bool {
        let warning = IssuedWarning {
            categories: &[
                "Warning",
                "UserWarning",
                "DeprecationWarning",
                "pytest.PytestDeprecationWarning",
            ],
            message: "The configuration option is unset.",
            message_complete: true,
            module: Some("pytest_asyncio.plugin"),
        };
        let boxed =
            |filters: &[&str]| Some(filters.iter().map(|filter| Box::from(*filter)).collect());
        WarningFilters {
            configured: boxed(configured),
            command_line: boxed(command_line),
        }
        .may_raise(&warning)
    }

    #[test]
    fn the_warning_filter_matched_first_decides() {
        assert!(!raises(&[], &[]));
        assert!(raises(&["error"], &[]));
        assert!(raises(&["e"], &[]));
        assert!(!raises(&["error", "ignore::DeprecationWarning"], &[]));
        assert!(raises(&["ignore::DeprecationWarning"], &["error"]));
        assert!(!raises(&["error::RuntimeWarning"], &[]));
        assert!(raises(&["error::pytest.PytestDeprecationWarning"], &[]));
        assert!(raises(&["error:THE configuration"], &[]));
        assert!(!raises(&["error:another message"], &[]));
        assert!(!raises(&["error", "ignore:the configuration option"], &[]));
        assert!(raises(&["error:::pytest_asyncio"], &[]));
        assert!(!raises(&[], &["error:::pytest_asyncio"]));
        assert!(!raises(&["error:::another_module"], &[]));
    }

    #[test]
    fn a_warning_filter_that_may_match_does_not_hide_an_error() {
        assert!(raises(&["error:.*unset"], &[]));
        assert!(raises(&["error", "ignore:.*unset"], &[]));
        assert!(raises(&["error", "ignore::mine.MyWarning"], &[]));
        assert!(raises(&["error::4"], &[]));
        assert!(raises(&["error::NotAWarning"], &[]));
        assert!(raises(&["bogus"], &[]));
        assert!(raises(&["a:b:c:d:e:f"], &[]));
        assert!(!raises(&["ignore::mine.MyWarning"], &[]));
    }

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
            ConfigFile::Readable { asyncio_mode, .. } => asyncio_mode.mode(),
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
            match ConfigFile::readable(&addopts, written, false, false, &|_| Ok(None)) {
                ConfigFile::Readable { asyncio_mode, .. } => asyncio_mode.mode(),
                _ => panic!("the configuration is readable"),
            }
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
        // `argparse` takes `-o=value` as `-o value`
        assert_eq!(
            mode(&["-o=asyncio_mode=strict"], auto),
            AsyncioMode::Unknown
        );
        assert_eq!(mode(&["-qo=asyncio_mode=auto"], auto), AsyncioMode::Auto);

        // the parse pytest takes the overrides from knows none of the options plugins add, so it
        // sets aside the rest of an argument from one of them, which then holds no `-o`
        assert_eq!(mode(&["-nauto"], strict), AsyncioMode::Strict);
        assert_eq!(mode(&["-n=auto"], strict), AsyncioMode::Strict);
        assert_eq!(mode(&["-n", "auto"], auto), AsyncioMode::Auto);
        assert_eq!(mode(&["-doasyncio_mode=strict"], auto), AsyncioMode::Auto);
        assert_eq!(
            mode(&["-qdo", "asyncio_mode=strict"], auto),
            AsyncioMode::Auto
        );
    }

    fn options(config: &ConfigFile) -> &ConfiguredOptions {
        match config {
            ConfigFile::Readable { options, .. } => options,
            _ => panic!("the configuration is readable"),
        }
    }

    /// the values of `option`, with no default
    fn values(option: &ListOption) -> Option<Vec<&str>> {
        option.values(&[])
    }

    #[test]
    fn reads_list_options() {
        let ini = ini_section(
            "[pytest]\npython_files = check_*.py 'odd name.py'\nnorecursedirs =\n    skipped\n    .*\n",
            "pytest",
        );
        assert_eq!(
            values(&options(&ini).python_files),
            Some(vec!["check_*.py", "odd name.py"])
        );
        assert_eq!(
            values(&options(&ini).norecursedirs),
            Some(vec!["skipped", ".*"])
        );
        assert_eq!(values(&options(&ini).python_classes), Some(vec![]));

        let pyproject = pyproject_toml(
            "[tool.pytest.ini_options]\npython_classes = \"Check Suite\"\nusefixtures = [\"a\", \"b\"]\n",
        );
        assert_eq!(
            values(&options(&pyproject).python_classes),
            Some(vec!["Check", "Suite"])
        );
        assert_eq!(
            values(&options(&pyproject).usefixtures),
            Some(vec!["a", "b"])
        );

        let native = pyproject_toml("[tool.pytest]\ntestpaths = [\"tests\"]\n");
        assert_eq!(values(&options(&native).testpaths), Some(vec!["tests"]));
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
        let read = |addopts: &str| {
            let config = pyproject_toml(&format!(
                "[tool.pytest.ini_options]\naddopts = \"{addopts}\"\npython_classes = \"Check\"\n"
            ));
            let ConfigFile::Readable { options, .. } = config else {
                panic!("the configuration is readable");
            };
            options
        };
        let values = |option: &ListOption| option.values(&["Test"]).map(|values| values.join(" "));

        // an override that agrees with the configuration holds in every version
        assert_eq!(
            values(&read("-o python_classes=Check").python_classes).as_deref(),
            Some("Check")
        );
        // one that changes it applies from pytest 9.2 only
        assert_eq!(
            values(&read("-o python_classes=Suite").python_classes),
            None
        );
        assert_eq!(
            values(&read("-o=python_classes=Suite").python_classes),
            None
        );
        assert_eq!(
            values(&read("-qo=python_classes=Suite").python_classes),
            None
        );
        // one that gives an option the configuration does not give its default value holds too
        assert_eq!(
            values(&read("-o python_functions=Test").python_functions).as_deref(),
            Some("Test")
        );
        // each option is overridden on its own
        let options = read("-o python_files=check_*.py");
        assert_eq!(values(&options.python_files), None);
        assert_eq!(values(&options.python_classes).as_deref(), Some("Check"));
        // an argument that starts with an option a plugin adds holds no `-o` for the parse pytest
        // takes the overrides from
        assert_eq!(
            values(&read("-nauto").python_classes).as_deref(),
            Some("Check")
        );
        assert_eq!(
            values(&read("-dopython_classes=Suite").python_classes).as_deref(),
            Some("Check")
        );
    }
}
