//! the template engines a settings module configures, each with the language it renders a
//! template in and the directories it loads templates from
//!
//! ```py
//! TEMPLATES = [
//!     {"BACKEND": "django.template.backends.django.DjangoTemplates", "APP_DIRS": True},
//!     {"BACKEND": "django.template.backends.jinja2.Jinja2", "DIRS": [BASE_DIR / "jinja"]},
//! ]
//! ```
//!
//! renders the `templates` directory of every installed app in django's template language, and
//! `jinja` in jinja's. an engine is the class its `BACKEND` names, which `EngineHandler` makes
//! with the entry's `NAME`, `DIRS`, `APP_DIRS` and `OPTIONS`. what each of django's own backends
//! loads is read off its code: `BaseEngine.__init__` takes `DIRS` and `APP_DIRS`,
//! `BaseEngine.template_dirs` adds the `app_dirname` directory of every installed app, which
//! `Jinja2` hands its `FileSystemLoader` and `DjangoTemplates` hands its `Engine`, whose default
//! loaders search the same directories. a backend of the project's is one of these where it is a
//! subclass that changes none of what they read (`ENGINE_MEMBERS`)
//!
//! where that can't be told, of any engine, nothing is said of any of them: a template one of
//! them may load is not known to be rendered by the others alone

use ruff_db::files::File;
use ruff_db::system::{SystemPath, SystemPathBuf};
use ty_module_resolver::ImportingFile;
use ty_python_core::definition::DefinitionKind;

use crate::Db;
use crate::django_registry::setting_paths::{Import, Resolution, resolve};
use crate::django_registry::settings::{Entry, SettingRead, Value, module_settings};
use crate::django_registry::{App, INSTALLED_APPS, Settings};
use crate::types::ide_support::{
    ClassAttributeValue, class_attribute_value, class_inherits_unchanged, module_global_definition,
};

const TEMPLATES: &str = "TEMPLATES";

/// the backends whose loading is read here, by their qualified names
const DJANGO_TEMPLATES: &str = "django.template.backends.django.DjangoTemplates";
const JINJA2: &str = "django.template.backends.jinja2.Jinja2";

/// what django's backends bind and read as they load and render a template: what `BaseEngine`,
/// `DjangoTemplates` and `Jinja2` define, and the attributes their `__init__` sets that loading
/// reads. a subclass that binds one of them may load or render otherwise
const ENGINE_MEMBERS: &[&str] = &[
    "__init__",
    "app_dirname",
    "template_dirs",
    "iter_template_filenames",
    "from_string",
    "get_template",
    "get_templatetag_libraries",
    "template_context_processors",
    "engine",
    "env",
    "dirs",
    "app_dirs",
];

/// the keys of an engine's entry `EngineHandler` and `BaseEngine` take
const NAME_KEY: &str = "NAME";
const BACKEND_KEY: &str = "BACKEND";
const DIRS_KEY: &str = "DIRS";
const APP_DIRS_KEY: &str = "APP_DIRS";
const OPTIONS_KEY: &str = "OPTIONS";

/// the options that hand a backend loading of its own: `Engine`'s `loaders`, and `Jinja2`'s
/// `loader`, and its `environment`, a callable of the project's that is handed the loader and
/// may make an environment that loads from anywhere
const DJANGO_LOADER_OPTIONS: &[&str] = &["loaders"];
const JINJA2_LOADER_OPTIONS: &[&str] = &["loader", "environment"];

/// the language an engine renders a template in
#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize)]
pub enum TemplateLanguage {
    /// django's own, as `DjangoTemplates` renders it
    Django,
    /// jinja's, as django's `Jinja2` renders it
    Jinja,
}

/// a template engine a settings module configures
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub struct TemplateEngine {
    pub language: TemplateLanguage,
    /// directories the engine loads a template from, by its name relative to the directory
    pub directories: Box<[SystemPathBuf]>,
    /// whether `directories` are every one the engine loads from
    pub complete: bool,
}

/// the template engines the settings module `settings` configures once it has run, in order, or
/// `None` where one of them can't be told
#[salsa::tracked(returns(as_ref), heap_size = ruff_memory_usage::heap_size)]
pub fn template_engines(db: &dyn Db, settings: File) -> Option<Box<[TemplateEngine]>> {
    let importing =
        ImportingFile::File(settings, db.program_file(settings).resolver_environment(db));
    let reader = Settings::new(db, importing, settings);
    // django's own default is no engine at all, which a django whose defaults can't be found
    // gives no grounds for
    reader.defaults?;
    let entries = match reader.value(TEMPLATES) {
        Some(Value::Seq(entries)) => entries,
        Some(_) => return None,
        None if reader.into_undecided().is_empty() => return Some(Box::default()),
        None => return None,
    };

    let reader = Settings::new(db, importing, settings);
    entries
        .iter()
        .map(|entry| engine(db, importing, &reader, entry))
        .collect()
}

/// whether the module `file` binds `TEMPLATES` of its own once it has run, or may
pub fn binds_template_engines(db: &dyn Db, file: File) -> bool {
    !matches!(
        module_settings(db, file).read(TEMPLATES),
        SettingRead::Unbound
    )
}

/// the engine one entry of `TEMPLATES` makes
fn engine<'db>(
    db: &'db dyn Db,
    importing: ImportingFile<'db>,
    settings: &Settings<'_, 'db>,
    entry: &Value,
) -> Option<TemplateEngine> {
    let Value::Dict(entries) = entry else {
        return None;
    };
    // `BaseEngine.__init__` refuses a key it doesn't take
    if entries.iter().any(|Entry { key, .. }| {
        ![NAME_KEY, BACKEND_KEY, DIRS_KEY, APP_DIRS_KEY, OPTIONS_KEY].contains(&key.as_str())
    }) {
        return None;
    }
    let Some(Value::Str(backend, _)) = item(entries, BACKEND_KEY) else {
        return None;
    };
    let Resolution::Member { file, name, .. } = resolve(db, importing, backend, Import::Attribute)
    else {
        return None;
    };
    let class = module_global_definition(db, db.program_file(file), &name)?;
    if !matches!(class.kind(db), DefinitionKind::Class(_)) {
        return None;
    }
    let (language, loader_options) =
        match class_inherits_unchanged(db, class, &[DJANGO_TEMPLATES, JINJA2], ENGINE_MEMBERS)? {
            0 => (TemplateLanguage::Django, DJANGO_LOADER_OPTIONS),
            _ => (TemplateLanguage::Jinja, JINJA2_LOADER_OPTIONS),
        };

    let mut directories = Vec::new();
    let mut complete = true;
    let loading_of_its_own = match item(entries, OPTIONS_KEY) {
        None => false,
        Some(Value::Dict(options)) => options
            .iter()
            .any(|Entry { key, .. }| loader_options.contains(&key.as_str())),
        Some(_) => true,
    };
    if loading_of_its_own {
        // what such an engine loads, its `DIRS` among it or not, is its loaders' to say
        complete = false;
    } else {
        match item(entries, DIRS_KEY) {
            None => {}
            Some(Value::Seq(dirs)) => {
                for directory in dirs {
                    match absolute_path(directory) {
                        Some(directory) => directories.push(directory),
                        None => complete = false,
                    }
                }
            }
            Some(_) => complete = false,
        }

        match truthy(item(entries, APP_DIRS_KEY).unwrap_or(&Value::Bool(false))) {
            Some(false) => {}
            None => complete = false,
            Some(true) => {
                if let ClassAttributeValue::String(app_dirname) =
                    class_attribute_value(db, class, "app_dirname")
                {
                    for app in settings.apps() {
                        match app_directory(db, &app) {
                            Some(directory) => directories.push(directory.join(&app_dirname)),
                            None => complete = false,
                        }
                    }
                    // an app whose entry can't be resolved has a directory nothing here names
                    complete &= !settings
                        .undecided
                        .borrow()
                        .iter()
                        .any(|setting| setting == INSTALLED_APPS);
                } else {
                    complete = false;
                }
            }
        }
    }

    Some(TemplateEngine {
        language,
        directories: directories.into_boxed_slice(),
        complete,
    })
}

/// the value an engine's entry holds under `key`
fn item<'a>(entries: &'a [Entry], key: &str) -> Option<&'a Value> {
    entries
        .iter()
        .find(|entry| entry.key == key)
        .map(|entry| &entry.value)
}

/// what python's `bool` makes of `value`, where it can be told
fn truthy(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(value) => Some(*value),
        Value::Int(value) => Some(*value != 0),
        Value::None => Some(false),
        Value::Str(text, _) => Some(!text.is_empty()),
        Value::Seq(items) => Some(!items.is_empty()),
        Value::Dict(entries) => Some(!entries.is_empty()),
        Value::Prefix(items) if !items.is_empty() => Some(true),
        _ => None,
    }
}

/// the directory a `DIRS` entry names, its `..` folded away as `safe_join` folds it. a relative
/// one is taken against the directory django is started in, which nothing here knows
fn absolute_path(value: &Value) -> Option<SystemPathBuf> {
    let (Value::Str(path, _) | Value::Path(path)) = value else {
        return None;
    };
    let path = SystemPath::new(path.as_str());
    path.is_absolute().then(|| SystemPath::absolute(path, path))
}

/// the directory `AppConfig` takes an app to live in: its package's, where the config gives no
/// `path` of its own
fn app_directory(db: &dyn Db, app: &App<'_>) -> Option<SystemPathBuf> {
    if let Some(config) = app.config
        && !matches!(
            class_attribute_value(db, config, "path"),
            ClassAttributeValue::Absent
        )
    {
        return None;
    }
    let path = app
        .module?
        .file(db)?
        .path(db)
        .as_system_path()?
        .to_path_buf();
    // a module that is no package has no `__path__`, which `AppConfig` refuses
    if path.file_stem() != Some("__init__") {
        return None;
    }
    Some(path.parent()?.to_path_buf())
}
