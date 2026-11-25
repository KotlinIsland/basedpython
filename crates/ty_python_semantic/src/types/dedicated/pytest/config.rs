//! the parts of a project's pytest configuration that decide which plugins a session registers
//!
//! pytest reads its options from the first configuration file it finds walking up from the
//! paths it is given (`_pytest.config.findpaths.locate_config`). only `addopts` matters here:
//! `-p no:<name>` blocks a plugin, `-p <name>` loads one, and `--disable-plugin-autoload` stops
//! the `pytest11` entry points from loading
//!
//! the search starts from a test module's own directory, which is where pytest starts it when
//! the module is named on the command line. a run of a parent directory can find a different
//! file; that is the invocation's choice, not something the project's files record

use ruff_db::files::{File, system_path_to_file};
use ruff_db::source::source_text;
use ruff_db::system::{SystemPath, SystemPathBuf};
use rustc_hash::FxHashMap;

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
    for base in directory.ancestors() {
        for name in CONFIG_FILE_NAMES {
            let Ok(file) = system_path_to_file(db, base.join(name)) else {
                continue;
            };
            let (controls, native_toml) = match pytest_config_file(db, file) {
                ConfigFile::NoPytestConfiguration => continue,
                ConfigFile::Readable {
                    controls,
                    native_toml,
                    ..
                } => (ConfiguredControls::Read(controls), *native_toml),
                ConfigFile::Unreadable => (ConfiguredControls::Unreadable, false),
            };
            configurations.push(PytestConfiguration {
                directory: Some(base.to_path_buf()),
                controls,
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
    if depends_on_version || is_below_root {
        configurations.push(PytestConfiguration {
            directory: None,
            controls: ConfiguredControls::Default,
        });
    }
    if configurations.is_empty() {
        configurations.push(PytestConfiguration {
            directory: None,
            controls: ConfiguredControls::Default,
        });
    }
    configurations
}

/// the option of pytest's configuration that pytest-django sets django up by
const DJANGO_SETTINGS_OPTION: &str = "DJANGO_SETTINGS_MODULE";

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
        /// whether the configuration is native toml, which pytest reads since 9.0
        native_toml: bool,
        /// whether it holds [`DJANGO_SETTINGS_OPTION`]
        names_django_settings: bool,
    },
    /// the file holds pytest configuration that cannot be read, which pytest itself refuses
    Unreadable,
}

impl ConfigFile {
    fn readable(addopts: &[String], native_toml: bool, names_django_settings: bool) -> Self {
        Self::Readable {
            controls: PluginControls::from_arguments(addopts),
            native_toml,
            names_django_settings,
        }
    }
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
            ConfigFile::NoPytestConfiguration => ConfigFile::readable(&[], false, false),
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
    let Some(addopts) = section.get("addopts") else {
        return ConfigFile::readable(&[], false, names_django_settings);
    };
    shell_split(addopts).map_or(ConfigFile::Unreadable, |addopts| {
        ConfigFile::readable(&addopts, false, names_django_settings)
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
        None => ConfigFile::readable(&[], true, false),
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
            addopts.map_or(ConfigFile::Unreadable, |addopts| {
                ConfigFile::readable(
                    &addopts,
                    false,
                    options.contains_key(DJANGO_SETTINGS_OPTION),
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
    addopts.map_or(ConfigFile::Unreadable, |addopts| {
        ConfigFile::readable(&addopts, true, options.contains_key(DJANGO_SETTINGS_OPTION))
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
        ConfigFile, ImportMode, PluginArgument, PluginControls, parse_ini, pyproject_toml,
        shell_split,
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
                native_toml,
                false,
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
}
