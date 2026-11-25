//! a django project as django itself sees it: what an editor's django structure view lists
//!
//! ```py
//! # manage.py
//! os.environ.setdefault("DJANGO_SETTINGS_MODULE", "mysite.settings")
//!
//! # mysite/settings.py
//! INSTALLED_APPS = ["django.contrib.auth", "polls"]
//! ROOT_URLCONF = "mysite.urls"
//!
//! # polls/models.py
//! class Question(models.Model): ...
//! class Choice(models.Model):
//!     question = models.ForeignKey(Question, on_delete=models.CASCADE)
//! ```
//!
//! is the project `mysite.settings` with the apps `auth` and `polls`, in that order, `polls`
//! holding the models `Question` and `Choice`, whose `question` points at `polls.Question` and
//! is reached back from it as `choice_set`. every part of that is read through what the code
//! means rather than how it is spelled: an app's label is its app config's, found as django finds
//! it, a model is a class the checker knows to be one, a registration with the admin is a call
//! that resolves to django's own `register`, and a value the settings hold is what running the
//! settings module makes of it, each operation the one the checker resolves it to
//!
//! what django registers is what running its modules registers, so only the modules django
//! imports count: the settings module, each installed app's package, `apps` and `models` modules,
//! what each app config's `ready` imports, the `admin` modules the admin's autodiscovery imports,
//! the url tree, and whatever those import in turn
//!
//! what cannot be told is left out rather than guessed: an app whose config cannot be decided, a
//! model that may or may not be abstract, a field django may or may not give a model, a relation
//! whose target cannot be read, whether a model is in the admin where a registration can't be
//! read, and a type the field class does not declare (django's own source declares none;
//! django-stubs do). a setting whose value can't be told in full is named in the project's
//! `undecided`, so a list read from it is not taken for the whole of it

mod facts;
mod settings;

use compact_str::CompactString;
use ruff_db::files::{File, FileRange};
use ruff_db::parsed::parsed_module;
use ruff_db::system::SystemPath;
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::{FxHashMap, FxHashSet};
use ty_module_resolver::{ImportingFile, Module, ModuleName, file_to_module, resolve_real_module};
use ty_project::Db;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_semantic::django_settings as settings_source;
use ty_python_semantic::types::ide_support::{
    ClassAttributeValue, DjangoMetaString, DjangoModelField, DjangoRelation, DjangoRelationKind,
    DjangoRelationTarget, ResolvedDefinition, class_attribute_function, class_attribute_value,
    class_definition_mro, django_model_structure, django_module_models, module_global_classes,
    module_global_definition, string_literal_value,
};
use ty_python_semantic::{SemanticModel, with_display_for_file};

use crate::NavigationTarget;
use crate::declaration::declaration;
use crate::django_template::{django_settings_naming, resolve_django_template};
use crate::endpoints::{callee, django_routes};
use crate::goto::navigation_target;

use facts::{
    ADMIN_MODULE, AdminArgument, ClassRole, Event, Method, ReceiverFact, Registration, Runs,
    SITE_REGISTER, SITE_UNREGISTER, Site, file_classes, file_facts, function_facts,
};
use settings::{SettingRead, Value, module_settings};

/// the setting that lists the installed apps
const INSTALLED_APPS: &str = "INSTALLED_APPS";
/// the setting naming the urlconf module django starts its url tree at
const ROOT_URLCONF: &str = "ROOT_URLCONF";
/// the setting holding the database connections
const DATABASES: &str = "DATABASES";
/// the module holding django's default for every setting
const GLOBAL_SETTINGS: &str = "django.conf.global_settings";

/// the classes django gives a role to, by their qualified names
const MODEL: &str = "django.db.models.base.Model";
const APP_CONFIG: &str = "django.apps.config.AppConfig";
const ADMIN_CONFIG: &str = "django.contrib.admin.apps.AdminConfig";
const MODEL_ADMIN: &str = "django.contrib.admin.options.ModelAdmin";

/// the label of the app whose config names the class of `admin.site`, in `default_site`
const ADMIN_LABEL: &str = "admin";
const DEFAULT_SITE_ATTRIBUTE: &str = "default_site";
/// the method of an app config django calls once every app is registered
const READY: &str = "ready";
/// the package django's own modules are in, whose app configs' `ready` registers nothing with
/// the admin but the autodiscovery the admin's own runs
const DJANGO_PACKAGE: &str = "django";

/// the calls a view renders a template with, with where they take its name
const TEMPLATE_RENDERERS: [(&str, &str, usize); 3] = [
    ("django.shortcuts.render", "template_name", 1),
    (
        "django.template.loader.render_to_string",
        "template_name",
        0,
    ),
    ("django.template.response.TemplateResponse", "template", 1),
];
/// the attribute and the method a class-based view names its templates with
const TEMPLATE_NAME: &str = "template_name";
const GET_TEMPLATE_NAMES: &str = "get_template_names";

/// the package django's own management commands are modules of
const CORE_COMMANDS: &str = "django.core.management.commands";
/// what `get_commands` names the app of django's own commands
const CORE_COMMANDS_APP: &str = "django";
/// the modules of an app django imports as it sets it up
const MODELS_MODULE: &str = "models";
const APPS_MODULE: &str = "apps";
/// the package below an app that holds its management commands
const COMMANDS_PACKAGE: &str = "management.commands";

/// the database backend whose `NAME` is a file
const SQLITE_ENGINE: &str = "django.db.backends.sqlite3";
/// what django's sqlite backend takes a database kept in memory to be named
const SQLITE_IN_MEMORY: &str = ":memory:";
const SQLITE_MEMORY_MODE: &str = "mode=memory";

/// a declaration the structure names: what it is called, and where it is
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructureSymbol {
    pub name: String,
    pub target: NavigationTarget,
}

/// one django project: a settings module and what it installs
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DjangoProjectStructure {
    /// the settings module, by its dotted name
    pub settings: StructureSymbol,
    /// the module `ROOT_URLCONF` names
    pub urlconf: Option<StructureSymbol>,
    /// the `manage.py` that points `DJANGO_SETTINGS_MODULE` at the settings
    pub manage: Option<StructureSymbol>,
    /// `INSTALLED_APPS`, in their order
    pub apps: Vec<DjangoAppStructure>,
    /// every command `manage.py` runs, by name
    pub commands: Vec<DjangoCommandStructure>,
    /// `DATABASES`, in the order the settings write them
    pub databases: Vec<DjangoDatabaseStructure>,
    /// the settings whose value can't be told in full, by name: what is read from one, the apps
    /// or the databases, may be missing some of it
    pub undecided: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DjangoAppStructure {
    /// `AppConfig.label`
    pub label: String,
    /// `AppConfig.name`, the app's module
    pub name: String,
    /// its app config class, when it has one of its own
    pub config: Option<StructureSymbol>,
    /// its package
    pub module: Option<StructureSymbol>,
    /// not one of the project's own
    pub external: bool,
    pub models: Vec<DjangoModelStructure>,
    pub admins: Vec<DjangoAdminStructure>,
    pub views: Vec<DjangoViewStructure>,
    pub forms: Vec<StructureSymbol>,
    pub serializers: Vec<StructureSymbol>,
    pub receivers: Vec<DjangoReceiverStructure>,
    /// its `management/commands` modules, by command name
    pub commands: Vec<StructureSymbol>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DjangoModelStructure {
    pub symbol: StructureSymbol,
    /// `None` where whether django makes it abstract can't be told
    pub abstract_model: Option<bool>,
    /// `None` where whether it is a proxy can't be told
    pub proxy: Option<bool>,
    pub fields: Vec<DjangoFieldStructure>,
    /// the admin classes registering it
    pub admins: Vec<StructureSymbol>,
    /// whether it is registered with the admin at all. `None` where a registration that can't
    /// be read may register it
    pub in_admin: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DjangoFieldStructure {
    pub symbol: StructureSymbol,
    /// the field class: `CharField`
    pub kind: String,
    /// what reading the field off an instance gives
    pub type_name: Option<String>,
    /// `app_label.Model` of the abstract model the field is copied from
    pub inherited_from: Option<String>,
    pub relation: Option<DjangoRelationStructure>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationKind {
    ForeignKey,
    OneToOne,
    ManyToMany,
}

impl RelationKind {
    /// the name a client sees
    pub const fn as_str(self) -> &'static str {
        match self {
            RelationKind::ForeignKey => "foreignKey",
            RelationKind::OneToOne => "oneToOne",
            RelationKind::ManyToMany => "manyToMany",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DjangoRelationStructure {
    pub kind: RelationKind,
    /// `app_label.Model`
    pub target: String,
    pub target_symbol: Option<StructureSymbol>,
    /// the reverse accessor django adds to the target
    pub related_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DjangoAdminStructure {
    pub symbol: StructureSymbol,
    /// `app_label.Model` of each model it is registered for
    pub models: Vec<String>,
    /// `Some(false)` when nothing registers it. `None` for an inline, and where a registration
    /// that could not be read may
    pub registered: Option<bool>,
    pub inline: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewKind {
    Function,
    Class,
}

impl ViewKind {
    /// the name a client sees
    pub const fn as_str(self) -> &'static str {
        match self {
            ViewKind::Function => "function",
            ViewKind::Class => "class",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DjangoViewStructure {
    pub symbol: StructureSymbol,
    pub kind: ViewKind,
    /// every path a route reaches it at
    pub routes: Vec<String>,
    /// the templates it renders, each by the name it is written as. `None` where which it
    /// renders can't be told
    pub templates: Option<Vec<StructureSymbol>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DjangoReceiverStructure {
    pub symbol: StructureSymbol,
    /// the signal: a name of django's own, or the dotted path of another
    pub signal: String,
    /// `app_label.Model` of the model `sender=` names
    pub sender: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DjangoCommandStructure {
    pub name: String,
    /// the label of the app it is defined by, `django` for django's own
    pub app: String,
    /// `Command.help`, where it is a string
    pub help: Option<String>,
    /// the `Command` class
    pub symbol: Option<StructureSymbol>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DjangoDatabaseStructure {
    pub alias: String,
    pub engine: String,
    pub name: Option<String>,
    pub host: Option<String>,
    pub port: Option<String>,
    pub user: Option<String>,
    /// where the entry is written
    pub symbol: Option<StructureSymbol>,
}

/// every django project of the session's project: one for each `manage.py` that names a
/// settings module, or the one settings module another script names where no `manage.py` does
pub fn django_structure(db: &dyn Db) -> Vec<DjangoProjectStructure> {
    let namings = django_settings_naming(db, db.project());
    let mut projects: Vec<(Option<File>, File)> = settings_source::entry_points(db, namings)
        .filter_map(|naming| {
            let settings = settings_source::settings_file(db, std::slice::from_ref(naming))?;
            Some((Some(naming.file()), settings))
        })
        .collect();
    if projects.is_empty()
        && let Some(settings) = settings_source::settings_file(db, namings)
    {
        projects.push((None, settings));
    }
    let mut seen = FxHashSet::default();
    projects
        .into_iter()
        .filter(|(_, settings)| seen.insert(*settings))
        .filter_map(|(manage, settings)| project_structure(db, manage, settings))
        .collect()
}

fn project_structure(
    db: &dyn Db,
    manage: Option<File>,
    settings: File,
) -> Option<DjangoProjectStructure> {
    let settings_file = db.program_file(settings);
    let settings_name = module_name_of(db, settings)?;
    let importing = ImportingFile::File(settings, settings_file.resolver_environment(db));
    let values = Settings::new(db, importing, settings);

    let root_urlconf = values.string(ROOT_URLCONF);
    let urlconf = root_urlconf
        .as_deref()
        .and_then(|name| resolve_real(db, importing, name));
    let apps = values.apps();

    let structure = Structure {
        db,
        settings,
        importing,
        apps: &apps,
        values: &values,
        project_files: project_modules(db),
    };
    let setup = structure.setup(urlconf);
    let registry = structure.registry(&setup);
    let views = structure.views(urlconf);

    let mut app_structures: Vec<DjangoAppStructure> =
        apps.iter().map(|app| structure.app(app)).collect();
    let all_models = structure.models(&setup);
    let index = ModelIndex::new(&all_models);
    for model in &all_models {
        let Some(app) = apps.iter().position(|app| app.label == model.label) else {
            continue;
        };
        if let Some(rendered) = structure.model(model, &index, &registry) {
            app_structures[app].models.push(rendered);
        }
    }
    let receivers = structure.receivers(&setup);
    for (index, app) in apps.iter().enumerate() {
        if app.external {
            continue;
        }
        let rendered = &mut app_structures[index];
        rendered.admins = structure.admins(app, &registry);
        rendered.views = views
            .iter()
            .filter(|view| structure.app_of_module(&view.module) == Some(index))
            .map(|view| view.structure.clone())
            .collect();
        rendered.receivers = receivers
            .iter()
            .filter(|(module, _)| structure.app_of_module(module) == Some(index))
            .map(|(_, receiver)| receiver.clone())
            .collect();
    }

    let commands = structure.commands();
    let databases = values.databases();
    Some(DjangoProjectStructure {
        settings: StructureSymbol {
            name: settings_name,
            target: file_target(settings),
        },
        urlconf: urlconf.map(|file| StructureSymbol {
            name: root_urlconf.unwrap_or_default(),
            target: file_target(file),
        }),
        manage: manage.map(|manage| StructureSymbol {
            name: manage
                .path(db)
                .as_system_path()
                .and_then(SystemPath::file_name)
                .unwrap_or_default()
                .to_string(),
            target: file_target(manage),
        }),
        commands,
        databases,
        apps: app_structures,
        undecided: values.undecided.into_inner(),
    })
}

/// what the settings module holds once it has run, with django's default for each setting it
/// leaves alone, and the name of each setting read whose value can't be told
struct Settings<'a, 'db> {
    db: &'db dyn Db,
    importing: ImportingFile<'db>,
    own: &'a settings::ModuleSettings,
    defaults: Option<&'a settings::ModuleSettings>,
    undecided: std::cell::RefCell<Vec<String>>,
}

impl<'a, 'db: 'a> Settings<'a, 'db> {
    fn new(db: &'db dyn Db, importing: ImportingFile<'db>, settings: File) -> Self {
        Self {
            db,
            importing,
            own: module_settings(db, settings),
            defaults: resolve_real(db, importing, GLOBAL_SETTINGS)
                .map(|global| module_settings(db, global)),
            undecided: std::cell::RefCell::new(Vec::new()),
        }
    }

    /// marks the setting `name` as one whose value can't be told in full
    fn undecided(&self, name: &str) {
        let mut undecided = self.undecided.borrow_mut();
        if !undecided.iter().any(|known| known == name) {
            undecided.push(name.to_string());
        }
    }

    /// the value of the setting `name`: `None` where neither the settings module nor django's
    /// defaults bind it, and where it can't be told, which marks it undecided
    fn value(&self, name: &str) -> Option<&'a Value> {
        let read = match self.own.read(name) {
            SettingRead::Unbound => self
                .defaults
                .map_or(SettingRead::Unbound, |defaults| defaults.read(name)),
            read => read,
        };
        match read {
            SettingRead::Bound(Value::Unknown) | SettingRead::Unknown => {
                self.undecided(name);
                None
            }
            SettingRead::Bound(value) => Some(value),
            SettingRead::Unbound => None,
        }
    }

    /// the string the setting `name` holds
    fn string(&self, name: &str) -> Option<String> {
        match self.value(name)? {
            Value::Str(text) => Some(text.to_string()),
            _ => {
                self.undecided(name);
                None
            }
        }
    }

    /// the apps `INSTALLED_APPS` installs, each resolved as django resolves its entry
    fn apps(&self) -> Vec<App<'db>> {
        let Some(value) = self.value(INSTALLED_APPS) else {
            return Vec::new();
        };
        let entries = match value {
            Value::Seq(entries) => entries,
            // the apps it starts with are installed, and what follows them can't be told
            Value::Prefix(entries) => {
                self.undecided(INSTALLED_APPS);
                entries
            }
            _ => {
                self.undecided(INSTALLED_APPS);
                return Vec::new();
            }
        };
        let mut apps = Vec::new();
        for entry in entries {
            let app = match entry {
                Value::Str(entry) => App::resolve(self.db, self.importing, entry),
                _ => None,
            };
            match app {
                Some(app) => apps.push(app),
                None => self.undecided(INSTALLED_APPS),
            }
        }
        apps
    }

    /// each entry of `DATABASES` whose engine can be read
    fn databases(&self) -> Vec<DjangoDatabaseStructure> {
        let Some(value) = self.value(DATABASES) else {
            return Vec::new();
        };
        let Value::Dict(entries) = value else {
            self.undecided(DATABASES);
            return Vec::new();
        };
        let mut databases = Vec::new();
        for entry in entries {
            match self.database(entry) {
                Some(database) => databases.push(database),
                None => self.undecided(DATABASES),
            }
        }
        databases
    }

    fn database(&self, entry: &settings::Entry) -> Option<DjangoDatabaseStructure> {
        let Value::Dict(items) = &entry.value else {
            return None;
        };
        let setting = |name: &str| {
            items
                .iter()
                .find(|item| item.key == name)
                .map(|item| &item.value)
        };
        // django takes an empty string for a setting left at its default
        let text = |name: &str| match setting(name) {
            Some(Value::Str(text)) if !text.is_empty() => Some(text.to_string()),
            _ => None,
        };
        let engine = text("ENGINE")?;
        let name = if engine == SQLITE_ENGINE {
            // a file, given where django finds it, or a database django's sqlite backend keeps
            // in memory, which `is_in_memory_db` tells by its name
            match setting("NAME") {
                Some(Value::Str(name))
                    if name == SQLITE_IN_MEMORY || name.contains(SQLITE_MEMORY_MODE) =>
                {
                    Some(name.to_string())
                }
                Some(Value::Path(path) | Value::Str(path))
                    if SystemPath::new(path.as_str()).is_absolute() =>
                {
                    Some(path.to_string())
                }
                _ => None,
            }
        } else {
            text("NAME")
        };
        Some(DjangoDatabaseStructure {
            alias: entry.key.to_string(),
            engine,
            name,
            host: text("HOST"),
            port: text("PORT"),
            user: text("USER"),
            symbol: entry.written.map(|written| StructureSymbol {
                name: entry.key.to_string(),
                target: NavigationTarget::create(self.db, written.file, written.key, written.entry),
            }),
        })
    }
}

/// an installed app, resolved as django's `AppConfig.create` resolves its entry
struct App<'db> {
    label: String,
    name: String,
    config: Option<Definition<'db>>,
    /// the app's package
    module: Option<Module<'db>>,
    /// the module the entry names, which django imports first: the package, or the module of
    /// the config class the entry names
    entry_module: Option<Module<'db>>,
    external: bool,
}

impl<'db> App<'db> {
    /// the app an `INSTALLED_APPS` entry installs: the entry names its package, whose `apps`
    /// submodule may hold the config, or names a config class itself. `None` where which config
    /// django takes, and so the app's label, can't be told
    fn resolve(db: &'db dyn Db, importing: ImportingFile<'db>, entry: &str) -> Option<Self> {
        let found = resolve_module_named(db, importing, entry).map(|module| {
            let choice =
                match resolve_module_named(db, importing, &format!("{entry}.{APPS_MODULE}")) {
                    Some(apps) => default_app_config(db, apps),
                    None => AppConfigChoice::Base,
                };
            (choice, module)
        });
        let (config, module, entry_module) = match found {
            Some((AppConfigChoice::Class(config), module)) => {
                (Some(config), Some(module), Some(module))
            }
            Some((AppConfigChoice::Base, module)) => (None, Some(module), Some(module)),
            Some((AppConfigChoice::Undecided, _)) => return None,
            // an entry that is no module is the dotted path of a config class
            None => {
                let (module, class) = entry.rsplit_once('.')?;
                let module = resolve_module_named(db, importing, module)?;
                let file = db.program_file(module.file(db)?);
                let class = module_global_definition(db, file, class)?;
                if !is_class_of(db, class, APP_CONFIG) {
                    return None;
                }
                (Some(class), None, Some(module))
            }
        };
        let (name, label) = match config {
            None => (entry.to_string(), None),
            Some(config) => {
                let ClassAttributeValue::String(name) = class_attribute_value(db, config, "name")
                else {
                    return None;
                };
                let label = match class_attribute_value(db, config, "label") {
                    ClassAttributeValue::Absent => None,
                    ClassAttributeValue::String(label) => Some(label),
                    _ => return None,
                };
                (name, label)
            }
        };
        let module = module.or_else(|| resolve_module_named(db, importing, &name));
        let label = label.unwrap_or_else(|| name.rsplit('.').next().unwrap_or(&name).to_string());
        let external = module
            .and_then(|module| module.search_path(db))
            .is_none_or(|search_path| !search_path.is_first_party());
        Some(App {
            label,
            name,
            config,
            module,
            entry_module,
            external,
        })
    }

    /// whether the module `module` is the app's package or one inside it
    fn contains(&self, module: &str) -> bool {
        module
            .strip_prefix(self.name.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    }
}

/// which config class django takes for an app from its `apps` module
enum AppConfigChoice<'db> {
    /// a class of the module's
    Class(Definition<'db>),
    /// none: django's own `AppConfig`
    Base,
    /// which one can't be told, or django refuses to choose
    Undecided,
}

/// the config class django takes from an app's `apps` module, as `AppConfig.create` picks it:
/// the one `AppConfig` subclass among the module's globals that does not say `default = False`,
/// or else the one that says `default = True`. a class bound to two of the globals is two
/// candidates to django, which reads the module's members by name
fn default_app_config<'db>(db: &'db dyn Db, apps: Module<'db>) -> AppConfigChoice<'db> {
    let Some(file) = apps.file(db) else {
        return AppConfigChoice::Base;
    };
    let Some(globals) = module_global_classes(db, db.program_file(file)) else {
        return AppConfigChoice::Undecided;
    };
    let mut candidates = Vec::new();
    for (_, class) in globals {
        // django's own `AppConfig` is in every such module that imports it, and is no candidate
        if !is_class_of(db, class, APP_CONFIG)
            || qualified_name(db, class).as_deref() == Some(APP_CONFIG)
        {
            continue;
        }
        let default = match class_attribute_value(db, class, "default") {
            ClassAttributeValue::Absent => None,
            ClassAttributeValue::Bool(default) => Some(default),
            _ => return AppConfigChoice::Undecided,
        };
        candidates.push((class, default));
    }
    let not_refused: Vec<_> = candidates
        .iter()
        .filter(|(_, default)| *default != Some(false))
        .collect();
    if let [(only, _)] = not_refused.as_slice() {
        return AppConfigChoice::Class(*only);
    }
    let chosen: Vec<_> = not_refused
        .iter()
        .filter(|(_, default)| *default == Some(true))
        .collect();
    match chosen.as_slice() {
        [] => AppConfigChoice::Base,
        [(only, _)] => AppConfigChoice::Class(*only),
        // django refuses to start
        _ => AppConfigChoice::Undecided,
    }
}

/// a model django registers, with what it is
struct Model<'db> {
    definition: Definition<'db>,
    label: String,
    /// `app_label.ClassName`
    full_label: String,
}

/// the models django registers, by `app_label` and their name in lower case, as
/// `apps.get_model` finds the one a string names
struct ModelIndex<'a, 'db> {
    models: &'a [Model<'db>],
    by_label: FxHashMap<String, usize>,
}

impl<'a, 'db> ModelIndex<'a, 'db> {
    fn new(models: &'a [Model<'db>]) -> Self {
        Self {
            models,
            by_label: models
                .iter()
                .enumerate()
                .map(|(index, model)| (model.full_label.to_lowercase(), index))
                .collect(),
        }
    }

    /// the model a relation's string names, as django's `resolve_relation` resolves it against
    /// the model the field is on: `"self"`, a model of the same app, or `"app_label.Model"`
    fn lazy_target(
        &self,
        db: &dyn Db,
        model: &Model<'db>,
        reference: &str,
    ) -> Option<(String, Option<StructureSymbol>)> {
        let full = if reference == "self" {
            model.full_label.clone()
        } else if reference.contains('.') {
            reference.to_string()
        } else {
            format!("{}.{reference}", model.label)
        };
        let target = &self.models[*self.by_label.get(&full.to_lowercase())?];
        Some((
            target.full_label.clone(),
            Some(definition_symbol(db, target.definition)),
        ))
    }
}

/// one view a route reaches, with the module it is in
struct View {
    module: String,
    structure: DjangoViewStructure,
}

/// whether a model is registered with `admin.site` once django is set up
#[derive(Debug, Clone, PartialEq, Eq)]
enum Registered {
    /// by this admin class, or django's default `ModelAdmin`
    By(Option<AdminRef>),
    /// registered by an admin class that can't be read
    ByUnknown,
    Not,
    /// a registration of it that may or may not run, or whose admin can't be read
    Undecided,
}

/// what `admin.site._registry` holds once django is set up
struct Registry {
    /// each model a registration names, by `module.Class`
    models: FxHashMap<CompactString, Registered>,
    /// whether every registration with `admin.site` was read in full: where one wasn't, it may
    /// register any model
    complete: bool,
}

impl Registry {
    fn in_admin(&self, key: &str) -> Option<bool> {
        match self.models.get(key) {
            Some(Registered::By(_) | Registered::ByUnknown) => Some(true),
            Some(Registered::Undecided) => None,
            Some(Registered::Not) | None => self.complete.then_some(false),
        }
    }
}

/// what python runs as django is set up and its url tree imported
struct Setup {
    /// each module run whose running is read, in the order it first runs, with whether it
    /// certainly does
    modules: Vec<(File, Runs)>,
    /// each registration with an admin site, in the order they run
    registrations: Vec<(Registration, Runs)>,
    /// whether a call that may register with `admin.site` runs
    may_register: bool,
    receivers: Vec<(ReceiverFact, Runs)>,
}

/// the project's modules by name, stubs left out
struct ProjectModules {
    modules: Vec<(String, File)>,
}

struct Structure<'a, 'db> {
    db: &'db dyn Db,
    /// the settings module
    settings: File,
    importing: ImportingFile<'db>,
    apps: &'a [App<'db>],
    values: &'a Settings<'a, 'db>,
    project_files: ProjectModules,
}

impl<'db> Structure<'_, 'db> {
    /// the index of the app whose package holds `module`, the innermost where one app's package
    /// holds another's, as `apps.get_containing_app_config` decides it
    fn app_of_module(&self, module: &str) -> Option<usize> {
        self.apps
            .iter()
            .enumerate()
            .filter(|(_, app)| app.contains(module))
            .max_by_key(|(_, app)| app.name.len())
            .map(|(index, _)| index)
    }

    /// the label of the app a model is registered under: its `Meta.app_label`, or the app whose
    /// package holds its module
    fn model_label(&self, model: &ModelRef) -> Option<String> {
        match &model.app_label {
            MetaLabel::Literal(label) => Some(label.to_string()),
            MetaLabel::Unset => {
                let index = self.app_of_module(&model.module)?;
                Some(self.apps[index].label.clone())
            }
            MetaLabel::Unreadable => None,
        }
    }

    fn full_label(&self, model: &ModelRef) -> Option<String> {
        Some(format!("{}.{}", self.model_label(model)?, model.name))
    }

    /// what python runs as django sets the project up, in the order it runs it: the settings
    /// module, each installed app's entry module and its `apps` module, then each app's `models`
    /// module, then what each app config's `ready` runs, the admin's autodiscovery among it, and
    /// last the url tree django imports for its first request
    fn setup(&self, urlconf: Option<File>) -> Setup {
        let db = self.db;
        let mut walk = Walk {
            structure: self,
            visited: FxHashMap::default(),
            setup: Setup {
                modules: Vec::new(),
                registrations: Vec::new(),
                may_register: false,
                receivers: Vec::new(),
            },
        };
        walk.module(self.settings, Runs::Certainly);
        for app in self.apps {
            if let Some(file) = app.entry_module.and_then(|module| module.file(db)) {
                walk.module(file, Runs::Certainly);
            }
            if let Some(file) = self.app_submodule(app, APPS_MODULE) {
                walk.module(file, Runs::Certainly);
            }
        }
        for app in self.apps {
            if let Some(file) = self.app_submodule(app, MODELS_MODULE) {
                walk.module(file, Runs::Certainly);
            }
        }
        for app in self.apps {
            let Some(config) = app.config else {
                continue;
            };
            if is_class_of(db, config, ADMIN_CONFIG) {
                walk.autodiscover(ADMIN_MODULE, Runs::Certainly);
            }
            // django's own configs register nothing with the admin in `ready` but what the
            // admin's autodiscovery does
            if let Some(ready) = class_attribute_function(db, config, READY)
                && !is_djangos_own(db, ready)
            {
                walk.events(&function_facts(db, ready).events, Runs::Certainly);
            }
        }
        if let Some(urlconf) = urlconf {
            walk.module(urlconf, Runs::Certainly);
        }
        walk.setup
    }

    /// the file of the submodule `name` of `app`'s package
    fn app_submodule(&self, app: &App<'db>, name: &str) -> Option<File> {
        resolve_real(self.db, self.importing, &format!("{}.{name}", app.name))
    }

    /// whether what running `file` does is read: a module of the project's, or of an installed
    /// app's package. a library's other modules register nothing of an app's with django
    fn reads(&self, file: File) -> bool {
        let Some(module) =
            file_to_module(self.db, self.db.program_file(file).resolver_file(self.db))
        else {
            return false;
        };
        module
            .search_path(self.db)
            .is_some_and(ty_module_resolver::SearchPath::is_first_party)
            || self.app_of_module(module.name(self.db).as_str()).is_some()
    }

    /// every model django has registered once it is set up: those the modules it runs make, in
    /// the order it runs them
    fn models(&self, setup: &Setup) -> Vec<Model<'db>> {
        let db = self.db;
        let mut found = Vec::new();
        let mut seen = FxHashSet::default();
        for (file, _) in &setup.modules {
            if is_stub(db, *file) {
                continue;
            }
            for definition in django_module_models(db, db.program_file(*file)) {
                if !seen.insert(definition) {
                    continue;
                }
                let Some(model) = ModelRef::of(db, definition) else {
                    continue;
                };
                let (Some(label), Some(full_label)) =
                    (self.model_label(&model), self.full_label(&model))
                else {
                    continue;
                };
                found.push(Model {
                    definition,
                    label,
                    full_label,
                });
            }
        }
        found
    }

    /// the model `definition` makes as django has it once it is set up: `None` where another
    /// model stands in for it, as one its `Meta.swappable` setting names does
    fn model(
        &self,
        model: &Model<'db>,
        models: &ModelIndex<'_, 'db>,
        registry: &Registry,
    ) -> Option<DjangoModelStructure> {
        let db = self.db;
        let structure = django_model_structure(db, model.definition);
        if let Some(structure) = &structure
            && self.swapped(model, &structure.swappable)
        {
            return None;
        }
        let key = ModelRef::of(db, model.definition).map(|model| model.key());
        let registered = key.as_ref().and_then(|key| registry.models.get(key));
        let fields = structure
            .as_ref()
            .map(|structure| {
                structure
                    .fields
                    .iter()
                    .map(|field| self.field(model, models, field))
                    .collect()
            })
            .unwrap_or_default();
        Some(DjangoModelStructure {
            symbol: definition_symbol(db, model.definition),
            abstract_model: structure
                .as_ref()
                .and_then(|structure| structure.abstract_model),
            proxy: structure.as_ref().and_then(|structure| structure.proxy),
            fields,
            admins: match registered {
                Some(Registered::By(Some(admin))) => vec![admin.symbol()],
                _ => Vec::new(),
            },
            in_admin: key.as_ref().and_then(|key| registry.in_admin(key)),
        })
    }

    /// whether the setting a model's `Meta.swappable` names, where it is set, names another
    /// model, as django's `Options.swapped` decides it: then that model stands in for this one,
    /// which django leaves out of its models
    fn swapped(&self, model: &Model<'db>, swappable: &DjangoMetaString) -> bool {
        let DjangoMetaString::Literal(setting) = swappable else {
            return false;
        };
        let Some(swapped_for) = self.values.string(setting) else {
            return false;
        };
        match swapped_for.split_once('.') {
            Some((label, object)) if !object.contains('.') => {
                format!("{label}.{}", object.to_lowercase()) != model.full_label.to_lowercase()
            }
            // django takes a value it can't split for a model of its own
            _ => true,
        }
    }

    fn field(
        &self,
        model: &Model<'db>,
        models: &ModelIndex<'_, 'db>,
        field: &DjangoModelField<'db>,
    ) -> DjangoFieldStructure {
        let db = self.db;
        let file = field.declaration.file(db);
        let type_name = field.instance_type.map(|ty| {
            let env = SemanticModel::new(db, db.program_file(file)).program_environment();
            with_display_for_file(db, file, || ty.display(db, &env).to_string())
        });
        // what can't be told of a field is left out of it, and the field listed all the same
        let inherited_from = field
            .inherited_from
            .and_then(|base| self.full_label(&ModelRef::of(db, base)?));
        let relation = field
            .relation
            .as_ref()
            .and_then(|relation| self.relation(model, models, relation));
        DjangoFieldStructure {
            symbol: StructureSymbol {
                name: field.name.to_string(),
                target: navigation_target(db, &ResolvedDefinition::Definition(field.declaration)),
            },
            kind: field.class_name.to_string(),
            type_name,
            inherited_from,
            relation,
        }
    }

    fn relation(
        &self,
        model: &Model<'db>,
        models: &ModelIndex<'_, 'db>,
        relation: &DjangoRelation<'db>,
    ) -> Option<DjangoRelationStructure> {
        let db = self.db;
        let (target, target_symbol) = match &relation.target {
            DjangoRelationTarget::Model(target) => (
                self.full_label(&ModelRef::of(db, *target)?)?,
                Some(definition_symbol(db, *target)),
            ),
            DjangoRelationTarget::Lazy(reference) => models.lazy_target(db, model, reference)?,
            DjangoRelationTarget::Setting(setting) => {
                models.lazy_target(db, model, &self.values.string(setting)?)?
            }
            DjangoRelationTarget::Unknown => return None,
        };
        Some(DjangoRelationStructure {
            kind: match relation.kind {
                DjangoRelationKind::ForeignKey => RelationKind::ForeignKey,
                DjangoRelationKind::OneToOne => RelationKind::OneToOne,
                DjangoRelationKind::ManyToMany => RelationKind::ManyToMany,
            },
            target,
            target_symbol,
            related_name: relation
                .accessor
                .as_ref()
                .map(|accessor| accessor.with_app_label(&model.label)),
        })
    }

    /// the class `admin.site` is an instance of: the one the admin app's config names in
    /// `default_site`, as django's `DefaultAdminSite` makes it
    fn default_site_class(&self) -> Option<Definition<'db>> {
        let db = self.db;
        let config = self
            .apps
            .iter()
            .find(|app| app.label == ADMIN_LABEL)?
            .config?;
        let ClassAttributeValue::String(path) =
            class_attribute_value(db, config, DEFAULT_SITE_ATTRIBUTE)
        else {
            return None;
        };
        let (module, class) = path.rsplit_once('.')?;
        let module = resolve_module_named(db, self.importing, module)?;
        let class = module_global_definition(db, db.program_file(module.file(db)?), class)?;
        matches!(class.kind(db), DefinitionKind::Class(_)).then_some(class)
    }

    /// what the registrations with `admin.site` that run as django is set up add up to
    fn registry(&self, setup: &Setup) -> Registry {
        let db = self.db;
        let mut registry = Registry {
            models: FxHashMap::default(),
            complete: !setup.may_register,
        };
        let default_site = std::cell::OnceCell::new();
        for (registration, runs) in &setup.registrations {
            match registration.site {
                Site::Default => {}
                // a registration with another site leaves `admin.site` alone
                Site::Other => continue,
                Site::Unknown => {
                    registry.complete = false;
                    continue;
                }
            }
            let method = match &registration.method {
                Method::OfDefaultSite(attribute) => {
                    let method = default_site
                        .get_or_init(|| self.default_site_class())
                        .and_then(|class| class_attribute_function(db, class, attribute))
                        .and_then(|function| qualified_name(db, function));
                    match method.as_deref() {
                        Some(SITE_REGISTER) => Method::Register,
                        Some(SITE_UNREGISTER) => Method::Unregister,
                        // another method of the site's
                        Some(_) => continue,
                        None => {
                            registry.complete = false;
                            continue;
                        }
                    }
                }
                method => method.clone(),
            };
            let Some(models) = &registration.models else {
                registry.complete = false;
                continue;
            };
            for model in models {
                let state = registry
                    .models
                    .entry(model.key())
                    .or_insert(Registered::Not);
                *state = match (*runs, &method) {
                    (Runs::Maybe, _) => Registered::Undecided,
                    (Runs::Certainly, Method::Unregister) => Registered::Not,
                    (Runs::Certainly, _) => match state {
                        // a second registration is django's `AlreadyRegistered`, and the first
                        // stands
                        Registered::By(_) | Registered::ByUnknown => continue,
                        Registered::Undecided => Registered::Undecided,
                        Registered::Not => match &registration.admin {
                            AdminArgument::Default => Registered::By(None),
                            AdminArgument::Class(admin) => Registered::By(Some(admin.clone())),
                            AdminArgument::Unreadable => Registered::ByUnknown,
                        },
                    },
                };
            }
            if registration.admin == AdminArgument::Unreadable {
                // which admin class registers the models can't be told, so whether another is
                // registered can't either
                registry.complete = false;
            }
        }
        registry
    }

    /// the files of the project's own modules within `app`'s package
    fn app_files<'s>(&'s self, app: &'s App<'db>) -> impl Iterator<Item = File> + 's {
        self.project_files
            .modules
            .iter()
            .filter(|(module, _)| app.contains(module))
            .map(|(_, file)| *file)
    }

    fn app(&self, app: &App<'db>) -> DjangoAppStructure {
        let db = self.db;
        let mut forms = Vec::new();
        let mut serializers = Vec::new();
        let mut commands = Vec::new();
        if !app.external {
            for file in self.app_files(app) {
                for class in file_classes(db, file) {
                    match class.role {
                        ClassRole::Form => forms.push(class_symbol(file, class)),
                        ClassRole::Serializer => serializers.push(class_symbol(file, class)),
                        ClassRole::Admin { .. } => {}
                    }
                }
            }
            for (command, file) in self.app_command_modules(app) {
                commands.push(StructureSymbol {
                    name: command,
                    target: file_target(file),
                });
            }
        }
        DjangoAppStructure {
            label: app.label.clone(),
            name: app.name.clone(),
            config: app.config.map(|config| definition_symbol(db, config)),
            module: app
                .module
                .and_then(|module| module.file(db))
                .map(|file| StructureSymbol {
                    name: app.name.clone(),
                    target: file_target(file),
                }),
            external: app.external,
            models: Vec::new(),
            admins: Vec::new(),
            views: Vec::new(),
            forms,
            serializers,
            receivers: Vec::new(),
            commands,
        }
    }

    fn admins(&self, app: &App<'db>, registry: &Registry) -> Vec<DjangoAdminStructure> {
        let db = self.db;
        let mut admins = Vec::new();
        for file in self.app_files(app) {
            for class in file_classes(db, file) {
                let ClassRole::Admin { inline } = class.role else {
                    continue;
                };
                let reference = AdminRef {
                    file,
                    name: class.name.clone(),
                    name_range: class.name_range,
                    full_range: class.full_range,
                };
                let mut models: Vec<String> = registry
                    .models
                    .iter()
                    .filter(|(_, registered)| {
                        **registered == Registered::By(Some(reference.clone()))
                    })
                    .filter_map(|(model, _)| self.full_label(&ModelRef::from_key(db, model)?))
                    .collect();
                models.sort();
                let registered = if inline {
                    None
                } else if !models.is_empty() {
                    Some(true)
                } else if registry.complete
                    && !registry
                        .models
                        .values()
                        .any(|registered| *registered == Registered::Undecided)
                {
                    Some(false)
                } else {
                    None
                };
                admins.push(DjangoAdminStructure {
                    symbol: class_symbol(file, class),
                    models: if inline { Vec::new() } else { models },
                    registered,
                    inline,
                });
            }
        }
        admins
    }

    /// each view a route of the url tree from `urlconf` reaches, with every path it is reached at
    fn views(&self, urlconf: Option<File>) -> Vec<View> {
        let db = self.db;
        let Some(urlconf) = urlconf else {
            return Vec::new();
        };
        let mut views: Vec<(Definition<'db>, View, Option<Vec<String>>)> = Vec::new();
        for route in django_routes(db, db.program_file(urlconf)) {
            let ResolvedDefinition::Definition(handler) = route.handler else {
                continue;
            };
            let kind = match handler.kind(db) {
                DefinitionKind::Class(_) => ViewKind::Class,
                DefinitionKind::Function(_) => ViewKind::Function,
                _ => continue,
            };
            let templates = match kind {
                ViewKind::Class => class_templates(db, handler, route.as_view),
                ViewKind::Function => Some(function_templates(db, handler)),
            };
            if let Some((_, view, known)) = views.iter_mut().find(|(known, _, _)| *known == handler)
            {
                if !view.structure.routes.contains(&route.path) {
                    view.structure.routes.push(route.path);
                }
                *known = match (known.take(), templates) {
                    (Some(mut known), Some(templates)) => {
                        for template in templates {
                            if !known.contains(&template) {
                                known.push(template);
                            }
                        }
                        Some(known)
                    }
                    _ => None,
                };
                continue;
            }
            let Some(module) = module_name_of(db, handler.file(db)) else {
                continue;
            };
            views.push((
                handler,
                View {
                    module,
                    structure: DjangoViewStructure {
                        symbol: definition_symbol(db, handler),
                        kind,
                        routes: vec![route.path],
                        templates: None,
                    },
                },
                templates,
            ));
        }
        views
            .into_iter()
            .map(|(_, mut view, templates)| {
                view.structure.templates = templates.map(|templates| {
                    templates
                        .into_iter()
                        .filter_map(|name| {
                            let template = resolve_django_template(db, &name)?;
                            Some(StructureSymbol {
                                name,
                                target: file_target(template),
                            })
                        })
                        .collect()
                });
                view
            })
            .collect()
    }

    /// every signal receiver connected by what python runs as django is set up, with the module
    /// the receiver is in
    fn receivers(&self, setup: &Setup) -> Vec<(String, DjangoReceiverStructure)> {
        let db = self.db;
        let mut found: Vec<(String, DjangoReceiverStructure)> = Vec::new();
        for (receiver, _) in &setup.receivers {
            let structure = DjangoReceiverStructure {
                symbol: StructureSymbol {
                    name: receiver.name.to_string(),
                    target: NavigationTarget::create(
                        db,
                        receiver.file,
                        receiver.name_range,
                        receiver.full_range,
                    ),
                },
                signal: receiver.signal.to_string(),
                sender: receiver
                    .sender
                    .as_ref()
                    .and_then(|sender| self.full_label(sender)),
            };
            if !found.iter().any(|(_, known)| *known == structure) {
                found.push((receiver.module.to_string(), structure));
            }
        }
        found
    }

    /// the modules of the project in `app`'s `management/commands` package that django's
    /// `find_commands` lists, by command name
    fn app_command_modules(&self, app: &App<'db>) -> Vec<(String, File)> {
        let package = format!("{}.{COMMANDS_PACKAGE}.", app.name);
        let mut found: Vec<(String, File)> = self
            .project_files
            .modules
            .iter()
            .filter_map(|(module, file)| {
                let command = module.strip_prefix(&package)?;
                (!command.contains('.') && !command.starts_with('_') && !is_package(self.db, *file))
                    .then(|| (command.to_string(), *file))
            })
            .collect();
        found.sort();
        found
    }

    /// every command `manage.py` runs, as django's `get_commands` collects them: its own, then
    /// each installed app's, an app earlier in `INSTALLED_APPS` taking a name from a later one
    fn commands(&self) -> Vec<DjangoCommandStructure> {
        let db = self.db;
        let mut commands: FxHashMap<String, (String, File)> = FxHashMap::default();
        for (name, file) in command_modules(db, self.importing, CORE_COMMANDS) {
            commands.insert(name, (CORE_COMMANDS_APP.to_string(), file));
        }
        for app in self.apps.iter().rev() {
            for (name, file) in command_modules(
                db,
                self.importing,
                &format!("{}.{COMMANDS_PACKAGE}", app.name),
            ) {
                commands.insert(name, (app.label.clone(), file));
            }
        }
        let mut commands: Vec<_> = commands.into_iter().collect();
        commands.sort_by(|(left, _), (right, _)| left.cmp(right));
        commands
            .into_iter()
            .map(|(name, (app, file))| {
                let class = module_global_definition(db, db.program_file(file), "Command")
                    .filter(|class| matches!(class.kind(db), DefinitionKind::Class(_)));
                DjangoCommandStructure {
                    help: class.and_then(|class| match class_attribute_value(db, class, "help") {
                        ClassAttributeValue::String(help) => Some(help),
                        _ => None,
                    }),
                    symbol: class.map(|class| definition_symbol(db, class)),
                    name,
                    app,
                }
            })
            .collect()
    }
}

/// follows what running each module does, each module once, as python imports it once
struct Walk<'s, 'a, 'db> {
    structure: &'s Structure<'a, 'db>,
    /// each module reached, with whether it certainly runs
    visited: FxHashMap<File, Runs>,
    setup: Setup,
}

impl Walk<'_, '_, '_> {
    /// what running `file` does, where python runs it as `runs` says. a module reached again
    /// does nothing more, unless it now certainly runs where before it only may have
    fn module(&mut self, file: File, runs: Runs) {
        let first = match self.visited.get(&file) {
            Some(known) if *known >= runs => return,
            Some(_) => false,
            None => true,
        };
        self.visited.insert(file, runs);
        if !self.structure.reads(file) {
            return;
        }
        if first {
            self.setup.modules.push((file, runs));
        } else if let Some(entry) = self
            .setup
            .modules
            .iter_mut()
            .find(|(module, _)| *module == file)
        {
            entry.1 = runs;
        }
        let facts = file_facts(self.structure.db, file);
        self.events(&facts.events, runs);
    }

    /// the submodule `name` of each installed app, imported as `autodiscover_modules` imports it
    fn autodiscover(&mut self, name: &str, runs: Runs) {
        let structure = self.structure;
        for app in structure.apps {
            if let Some(file) = structure.app_submodule(app, name) {
                self.module(file, runs);
            }
        }
    }

    fn events(&mut self, events: &[(Event, Runs)], runs: Runs) {
        for (event, event_runs) in events {
            let runs = runs.and(*event_runs);
            match event {
                Event::Import(file) => self.module(*file, runs),
                Event::Autodiscover(name) => self.autodiscover(name, runs),
                Event::Registration(registration) => {
                    match self.setup.registrations.iter_mut().find(|(known, _)| {
                        known.file == registration.file && known.range == registration.range
                    }) {
                        Some((_, known)) => *known = (*known).max(runs),
                        None => self.setup.registrations.push((registration.clone(), runs)),
                    }
                }
                Event::MayRegister => self.setup.may_register = true,
                Event::Receiver(receiver) => {
                    if !self
                        .setup
                        .receivers
                        .iter()
                        .any(|(known, _)| known == receiver)
                    {
                        self.setup.receivers.push((receiver.clone(), runs));
                    }
                }
            }
        }
    }
}

/// the modules of the package `package` that django's `find_commands` takes for commands: each
/// module, not a package, whose name does not start with an underscore
fn command_modules(
    db: &dyn Db,
    importing: ImportingFile<'_>,
    package: &str,
) -> Vec<(String, File)> {
    let Some(package) =
        ModuleName::new(package).and_then(|name| resolve_real_module(db, importing, &name))
    else {
        return Vec::new();
    };
    // a stub package beside the one python imports lists its submodules too, so each is
    // resolved again as python imports it
    package
        .all_submodules(db)
        .iter()
        .filter_map(|module| {
            let name = module.name(db).components().last()?.to_string();
            let file = resolve_real_module(db, importing, module.name(db))?.file(db)?;
            (!name.starts_with('_') && !is_stub(db, file) && !is_package(db, file))
                .then_some((name, file))
        })
        .collect::<FxHashMap<String, File>>()
        .into_iter()
        .collect()
}

/// the templates a class-based view renders where a route reaches it, `as_view` the call that
/// route makes it a view with: `as_view(template_name=...)`, or else the class's own
/// `template_name`, as django's `get_template_names` takes it. a class whose
/// `get_template_names` is not django's renders what that method returns, read where it returns
/// a list of strings. `None` where what it renders can't be told
fn class_templates(
    db: &dyn Db,
    class: Definition<'_>,
    as_view: Option<FileRange>,
) -> Option<Vec<String>> {
    if let Some(method) = class_attribute_function(db, class, GET_TEMPLATE_NAMES)
        && !is_djangos_own(db, method)
    {
        return returned_template_names(db, method);
    }
    match as_view.map(|as_view| as_view_keyword(db, as_view, TEMPLATE_NAME)) {
        Some(Keyword::Given(name)) => return Some(vec![name]),
        Some(Keyword::Unreadable) => return None,
        Some(Keyword::Absent) | None => {}
    }
    match class_attribute_value(db, class, TEMPLATE_NAME) {
        ClassAttributeValue::String(name) => Some(vec![name]),
        // a class with no template name renders none by it
        ClassAttributeValue::Absent => Some(Vec::new()),
        _ => None,
    }
}

/// a string keyword argument of a call
enum Keyword {
    Absent,
    Given(String),
    /// given something other than a string, or it may be given through `**`
    Unreadable,
}

/// the keyword `name` of the `as_view(...)` call at `call`
fn as_view_keyword(db: &dyn Db, call: FileRange, name: &str) -> Keyword {
    struct Finder<'ast> {
        range: TextRange,
        found: Option<&'ast ast::ExprCall>,
    }
    impl<'ast> Visitor<'ast> for Finder<'ast> {
        fn visit_expr(&mut self, expr: &'ast Expr) {
            if let Expr::Call(call) = expr
                && call.range() == self.range
            {
                self.found = Some(call);
                return;
            }
            if expr.range().contains_range(self.range) {
                walk_expr(self, expr);
            }
        }
    }
    let file = db.program_file(call.file());
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let mut finder = Finder {
        range: call.range(),
        found: None,
    };
    finder.visit_body(parsed.suite());
    let Some(found) = finder.found else {
        return Keyword::Unreadable;
    };
    if found
        .arguments
        .keywords
        .iter()
        .any(|keyword| keyword.arg.is_none())
    {
        return Keyword::Unreadable;
    }
    let Some(keyword) = found.arguments.find_keyword(name) else {
        return Keyword::Absent;
    };
    let model = SemanticModel::new(db, file);
    string_literal_value(&model, &keyword.value).map_or(Keyword::Unreadable, Keyword::Given)
}

/// the names a project's `get_template_names` returns: a list or tuple of strings at every
/// `return` of its body. `None` where one returns anything else
fn returned_template_names(db: &dyn Db, method: Definition<'_>) -> Option<Vec<String>> {
    struct Returns<'ast>(Vec<Option<&'ast Expr>>);
    impl<'ast> Visitor<'ast> for Returns<'ast> {
        fn visit_stmt(&mut self, stmt: &'ast Stmt) {
            match stmt {
                Stmt::Return(ret) => self.0.push(ret.value.as_deref()),
                Stmt::FunctionDef(_) | Stmt::ClassDef(_) => {}
                _ => ruff_python_ast::visitor::walk_stmt(self, stmt),
            }
        }
    }
    let DefinitionKind::Function(node) = method.kind(db) else {
        return None;
    };
    let file = method.program_file(db);
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let model = SemanticModel::new(db, file);
    let mut returns = Returns(Vec::new());
    returns.visit_body(&node.node(&parsed).body);
    let mut names = Vec::new();
    for returned in returns.0 {
        let (Expr::List(ast::ExprList { elts, .. }) | Expr::Tuple(ast::ExprTuple { elts, .. })) =
            returned?
        else {
            return None;
        };
        for element in elts {
            let name = string_literal_value(&model, element)?;
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    Some(names)
}

/// the templates a function view renders by a name written where it renders: `render(request,
/// "polls/index.html")`, in the function's own body
fn function_templates(db: &dyn Db, function: Definition<'_>) -> Vec<String> {
    struct RenderVisitor<'a, 'db> {
        db: &'db dyn Db,
        model: &'a SemanticModel<'db>,
        found: Vec<String>,
    }

    impl<'ast> Visitor<'ast> for RenderVisitor<'_, '_> {
        fn visit_stmt(&mut self, stmt: &'ast Stmt) {
            // a nested function renders when it is called, which this one need not do
            if matches!(stmt, Stmt::FunctionDef(_) | Stmt::ClassDef(_)) {
                return;
            }
            ruff_python_ast::visitor::walk_stmt(self, stmt);
        }

        fn visit_expr(&mut self, expr: &'ast Expr) {
            if let Expr::Call(call) = expr
                && let Some(callee) = callee(self.db, self.model, call)
                && let Some((_, parameter, position)) = TEMPLATE_RENDERERS
                    .iter()
                    .find(|(renderer, _, _)| *renderer == callee)
                && let Some(name) = call.arguments.find_argument_value(parameter, *position)
            {
                let names = match name {
                    Expr::List(list) => &list.elts[..],
                    Expr::Tuple(tuple) => &tuple.elts[..],
                    single => std::slice::from_ref(single),
                };
                self.found.extend(
                    names
                        .iter()
                        .filter_map(|name| string_literal_value(self.model, name)),
                );
            }
            if !matches!(expr, Expr::Lambda(_)) {
                walk_expr(self, expr);
            }
        }
    }

    let file = function.program_file(db);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let DefinitionKind::Function(node) = function.kind(db) else {
        return Vec::new();
    };
    let model = SemanticModel::new(db, file);
    let mut visitor = RenderVisitor {
        db,
        model: &model,
        found: Vec::new(),
    };
    visitor.visit_body(&node.node(&module).body);
    let mut found = Vec::new();
    for name in visitor.found {
        if !found.contains(&name) {
            found.push(name);
        }
    }
    found
}

/// the project's own modules by name, in path order, stubs left out
fn project_modules(db: &dyn Db) -> ProjectModules {
    let mut modules: Vec<(String, File)> = db
        .project()
        .files(db)
        .iter()
        .filter(|file| !is_stub(db, *file))
        .filter_map(|file| Some((module_name_of(db, file)?, file)))
        .collect();
    modules.sort_by(|(_, left), (_, right)| left.path(db).as_str().cmp(right.path(db).as_str()));
    ProjectModules { modules }
}

/// the module python imports for `name` from `importing`: its source rather than a stub, since
/// it is what python runs that registers an app, a model or a command
fn resolve_module_named<'db>(
    db: &'db dyn Db,
    importing: ImportingFile<'db>,
    name: &str,
) -> Option<Module<'db>> {
    resolve_real_module(db, importing, &ModuleName::new(name)?)
}

/// the file of the module python imports for `name`, its source rather than a stub
fn resolve_real(db: &dyn Db, importing: ImportingFile<'_>, name: &str) -> Option<File> {
    resolve_real_module(db, importing, &ModuleName::new(name)?)?.file(db)
}

fn module_name_of(db: &dyn Db, file: File) -> Option<String> {
    file_to_module(db, db.program_file(file).resolver_file(db))
        .map(|module| module.name(db).to_string())
}

/// whether `file` is a package's `__init__`
fn is_package(db: &dyn Db, file: File) -> bool {
    file.path(db)
        .as_system_path()
        .and_then(SystemPath::file_stem)
        == Some("__init__")
}

fn is_stub(db: &dyn Db, file: File) -> bool {
    matches!(file.path(db).extension(), Some("pyi" | "byi"))
}

fn file_target(file: File) -> NavigationTarget {
    NavigationTarget::new(file, TextRange::default())
}

fn definition_symbol(db: &dyn Db, definition: Definition<'_>) -> StructureSymbol {
    StructureSymbol {
        name: declaration(db, &ResolvedDefinition::Definition(definition))
            .map(|declaration| declaration.name)
            .unwrap_or_default(),
        target: navigation_target(db, &ResolvedDefinition::Definition(definition)),
    }
}

fn class_symbol(file: File, class: &facts::ClassFact) -> StructureSymbol {
    StructureSymbol {
        name: class.name.to_string(),
        target: NavigationTarget {
            file,
            focus_range: class.name_range,
            full_range: class.full_range,
        },
    }
}

/// `module.Name` of what `definition` declares
fn qualified_name(db: &dyn Db, definition: Definition<'_>) -> Option<String> {
    declaration(db, &ResolvedDefinition::Definition(definition))?.qualified_name
}

/// whether `definition` is one of django's own, made by a module of the `django` package
fn is_djangos_own(db: &dyn Db, definition: Definition<'_>) -> bool {
    qualified_name(db, definition)
        .is_some_and(|name| name.split('.').next() == Some(DJANGO_PACKAGE))
}

/// whether `class` makes a class that is `base`, or inherits from it, by their qualified names
fn is_class_of(db: &dyn Db, class: Definition<'_>, base: &str) -> bool {
    if !matches!(class.kind(db), DefinitionKind::Class(_)) {
        return false;
    }
    qualified_name(db, class).as_deref() == Some(base)
        || mro_names(db, class).iter().any(|name| name == base)
}

/// `module.Class` of every class in `class`'s mro but itself
fn mro_names(db: &dyn Db, class: Definition<'_>) -> Vec<String> {
    class_definition_mro(db, class)
        .into_iter()
        .filter_map(|base| {
            let module = file_to_module(db, base.file)?;
            Some(format!("{}.{}", module.name(db), base.name))
        })
        .collect()
}

/// a model's `Meta.app_label`
#[derive(Debug, Clone, PartialEq, Eq, Hash, get_size2::GetSize)]
enum MetaLabel {
    Unset,
    Literal(CompactString),
    Unreadable,
}

/// a model, by what identifies it whether it is read from a stub or from the module the stub
/// describes: its module and class name, with the `Meta.app_label` that decides its app
#[derive(Debug, Clone, PartialEq, Eq, Hash, get_size2::GetSize)]
struct ModelRef {
    module: CompactString,
    name: CompactString,
    app_label: MetaLabel,
}

impl ModelRef {
    fn of(db: &dyn Db, model: Definition<'_>) -> Option<Self> {
        let qualified = qualified_name(db, model)?;
        let (module, name) = qualified.rsplit_once('.')?;
        let app_label = match django_model_structure(db, model)?.app_label {
            DjangoMetaString::Unset => MetaLabel::Unset,
            DjangoMetaString::Literal(label) => MetaLabel::Literal(label.into()),
            DjangoMetaString::Unreadable => MetaLabel::Unreadable,
        };
        Some(ModelRef {
            module: module.into(),
            name: name.into(),
            app_label,
        })
    }

    fn key(&self) -> CompactString {
        compact_str::format_compact!("{}.{}", self.module, self.name)
    }

    /// the model a registry key names, read back through the module it is in
    fn from_key(db: &dyn Db, key: &str) -> Option<Self> {
        let (module, name) = key.rsplit_once('.')?;
        let file = file_of_module(db, module)?;
        let definition = module_global_definition(db, db.program_file(file), name)?;
        ModelRef::of(db, definition)
    }
}

/// the file of the module `module` as the project resolves it
fn file_of_module(db: &dyn Db, module: &str) -> Option<File> {
    let name = ModuleName::new(module)?;
    ty_module_resolver::resolve_module_confident(
        db,
        db.project().program(db).resolver_environment(db),
        &name,
    )?
    .file(db)
}

/// an admin class, by where it is declared
#[derive(Debug, Clone, PartialEq, Eq, Hash, get_size2::GetSize)]
struct AdminRef {
    file: File,
    name: CompactString,
    name_range: TextRange,
    full_range: TextRange,
}

impl AdminRef {
    fn symbol(&self) -> StructureSymbol {
        StructureSymbol {
            name: self.name.to_string(),
            target: NavigationTarget {
                file: self.file,
                focus_range: self.name_range,
                full_range: self.full_range,
            },
        }
    }
}
#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use ruff_db::files::system_path_to_file;
    use ruff_db::source::source_text;
    use ruff_db::testing::{
        assert_function_query_was_not_run, assert_function_query_was_not_run_by_name,
        assert_function_query_was_run,
    };
    use ruff_source_file::LineIndex;

    use crate::django_template::tests::{TemplateTest, with_forward_slashes};

    use super::{DjangoProjectStructure, StructureSymbol, django_structure};

    /// a django written as its source is, with no stubs beside it: enough of each module for
    /// the checker to know what the project's code means
    const DJANGO: &[(&str, &str)] = &[
        ("django/__init__.py", ""),
        ("django/apps/__init__.py", "from .config import AppConfig"),
        (
            "django/apps/config.py",
            "
            class AppConfig:
                def __init__(self, app_name, app_module): ...
            ",
        ),
        ("django/db/__init__.py", ""),
        (
            "django/db/models/__init__.py",
            "
            from .base import Model
            from .deletion import CASCADE
            from .fields import CharField, Field, IntegerField
            from .fields.related import ForeignKey, ManyToManyField, OneToOneField
            ",
        ),
        (
            "django/db/models/deletion.py",
            "def CASCADE(collector, field, sub_objs, using): ...",
        ),
        (
            "django/db/models/base.py",
            "
            class ModelBase(type):
                def __new__(cls, name, bases, attrs, **kwargs):
                    return super().__new__(cls, name, bases, attrs, **kwargs)

            class Model(metaclass=ModelBase):
                def __init__(self, *args, **kwargs): ...
            ",
        ),
        (
            "django/db/models/fields/__init__.py",
            "
            class Field:
                def __init__(self, verbose_name=None, name=None, primary_key=False,
                             max_length=None, null=False, blank=False, default=None): ...

            class CharField(Field): ...

            class IntegerField(Field): ...
            ",
        ),
        (
            "django/db/models/fields/related.py",
            "
            from django.db.models.fields import Field

            class RelatedField(Field): ...

            class ForeignObject(RelatedField):
                def __init__(self, to, on_delete, from_fields, to_fields, rel=None,
                             related_name=None, related_query_name=None,
                             limit_choices_to=None, parent_link=False, swappable=True,
                             **kwargs): ...

            class ForeignKey(ForeignObject):
                def __init__(self, to, on_delete, related_name=None, related_query_name=None,
                             limit_choices_to=None, parent_link=False, to_field=None,
                             db_constraint=True, **kwargs): ...

            class OneToOneField(ForeignKey):
                def __init__(self, to, on_delete, to_field=None, **kwargs):
                    kwargs['unique'] = True
                    super().__init__(to, on_delete, to_field=to_field, **kwargs)

            class ManyToManyField(RelatedField):
                def __init__(self, to, related_name=None, related_query_name=None,
                             limit_choices_to=None, symmetrical=None, through=None,
                             through_fields=None, db_constraint=True, db_table=None,
                             swappable=True, **kwargs): ...
            ",
        ),
        (
            "django/db/models/signals.py",
            "
            from django.dispatch import Signal

            class ModelSignal(Signal): ...

            post_save = ModelSignal()
            ",
        ),
        (
            "django/dispatch/__init__.py",
            "from django.dispatch.dispatcher import Signal, receiver",
        ),
        (
            "django/dispatch/dispatcher.py",
            "
            class Signal:
                def connect(self, receiver, sender=None, weak=True, dispatch_uid=None): ...

            def receiver(signal, **kwargs):
                def _decorator(func):
                    return func
                return _decorator
            ",
        ),
        (
            "django/conf/__init__.py",
            "
            class LazySettings: ...

            settings = LazySettings()
            ",
        ),
        (
            "django/conf/global_settings.py",
            "AUTH_USER_MODEL = 'auth.User'",
        ),
        ("django/contrib/__init__.py", ""),
        (
            "django/contrib/admin/__init__.py",
            "
            from django.contrib.admin.decorators import register
            from django.contrib.admin.options import ModelAdmin, StackedInline, TabularInline
            from django.contrib.admin.sites import site
            ",
        ),
        (
            "django/contrib/admin/options.py",
            "
            class BaseModelAdmin: ...
            class ModelAdmin(BaseModelAdmin): ...
            class InlineModelAdmin(BaseModelAdmin): ...
            class StackedInline(InlineModelAdmin): ...
            class TabularInline(InlineModelAdmin): ...
            ",
        ),
        (
            "django/contrib/admin/sites.py",
            "
            class AdminSite:
                def register(self, model_or_iterable, admin_class=None, **options): ...
                def unregister(self, model_or_iterable): ...

            site = AdminSite()
            ",
        ),
        (
            "django/contrib/admin/decorators.py",
            "
            def register(*models, site=None):
                def _model_admin_wrapper(admin_class):
                    return admin_class
                return _model_admin_wrapper
            ",
        ),
        (
            "django/contrib/admin/apps.py",
            "
            from django.apps import AppConfig

            class SimpleAdminConfig(AppConfig):
                default = False
                name = 'django.contrib.admin'

            class AdminConfig(SimpleAdminConfig):
                default = True
            ",
        ),
        ("django/contrib/auth/__init__.py", ""),
        (
            "django/contrib/auth/apps.py",
            "
            from django.apps import AppConfig

            class AuthConfig(AppConfig):
                name = 'django.contrib.auth'
            ",
        ),
        (
            "django/contrib/auth/base_user.py",
            "
            from django.db import models

            class AbstractBaseUser(models.Model):
                password = models.CharField(max_length=128)

                class Meta:
                    abstract = True
            ",
        ),
        (
            "django/contrib/auth/models.py",
            "
            from django.db import models
            from django.contrib.auth.base_user import AbstractBaseUser

            class Group(models.Model):
                name = models.CharField(max_length=150)

            class User(AbstractBaseUser):
                username = models.CharField(max_length=150)
                groups = models.ManyToManyField(Group, related_name='user_set')
            ",
        ),
        (
            "django/contrib/auth/admin.py",
            "
            from django.contrib import admin
            from django.contrib.auth.models import Group, User

            @admin.register(Group)
            class GroupAdmin(admin.ModelAdmin): ...

            @admin.register(User)
            class UserAdmin(admin.ModelAdmin): ...
            ",
        ),
        ("django/contrib/auth/management/__init__.py", ""),
        ("django/contrib/auth/management/commands/__init__.py", ""),
        (
            "django/contrib/auth/management/commands/createsuperuser.py",
            "
            from django.core.management.base import BaseCommand

            class Command(BaseCommand):
                help = 'Used to create a superuser.'
            ",
        ),
        (
            "django/forms/__init__.py",
            "
            from django.forms.forms import Form
            from django.forms.models import ModelForm
            ",
        ),
        (
            "django/forms/forms.py",
            "
            class BaseForm: ...
            class Form(BaseForm): ...
            ",
        ),
        (
            "django/forms/models.py",
            "
            from django.forms.forms import BaseForm

            class BaseModelForm(BaseForm): ...
            class ModelForm(BaseModelForm): ...
            ",
        ),
        (
            "django/urls/__init__.py",
            "from django.urls.conf import include, path",
        ),
        (
            "django/urls/conf.py",
            "
            def include(arg, namespace=None): ...
            def path(route, view, kwargs=None, name=None): ...
            ",
        ),
        (
            "django/views/__init__.py",
            "from django.views.generic.base import View",
        ),
        (
            "django/views/generic/__init__.py",
            "from django.views.generic.base import TemplateView, View",
        ),
        (
            "django/views/generic/base.py",
            "
            class View:
                @classmethod
                def as_view(cls, **initkwargs): ...

            class TemplateView(View):
                template_name = None
            ",
        ),
        (
            "django/shortcuts.py",
            "def render(request, template_name, context=None, content_type=None, status=None, using=None): ...",
        ),
        ("django/core/__init__.py", ""),
        ("django/core/management/__init__.py", ""),
        (
            "django/core/management/base.py",
            "
            class BaseCommand:
                help = ''
            ",
        ),
        ("django/core/management/commands/__init__.py", ""),
        (
            "django/core/management/commands/migrate.py",
            "
            from django.core.management.base import BaseCommand

            class Command(BaseCommand):
                help = 'Updates database schema.'
            ",
        ),
        (
            "django/core/management/commands/check.py",
            "
            from django.core.management.base import BaseCommand

            class Command(BaseCommand):
                help = 'Checks the entire Django project for potential problems.'
            ",
        ),
    ];

    const MANAGE: (&str, &str) = (
        "manage.py",
        "
        import os

        def main():
            os.environ.setdefault('DJANGO_SETTINGS_MODULE', 'project.settings')
        ",
    );

    /// a project of `polls`, installed after two of django's own apps
    fn polls(extra: &[(&str, &str)]) -> TemplateTest {
        TemplateTest::with_site_packages(&polls_sources(extra), DJANGO)
    }

    fn polls_sources<'a>(extra: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
        let mut sources = vec![
            MANAGE,
            ("project/__init__.py", ""),
            (
                "project/settings.py",
                "
                from pathlib import Path

                BASE_DIR = Path(__file__).resolve().parent.parent

                INSTALLED_APPS = [
                    'django.contrib.admin',
                    'django.contrib.auth',
                    'polls',
                ]

                ROOT_URLCONF = 'project.urls'

                DATABASES = {
                    'default': {
                        'ENGINE': 'django.db.backends.sqlite3',
                        'NAME': BASE_DIR / 'db.sqlite3',
                    },
                    'replica': {
                        'ENGINE': 'django.db.backends.postgresql',
                        'NAME': 'polls',
                        'USER': 'reader',
                        'PASSWORD': 'not sent',
                        'HOST': 'db.example',
                        'PORT': '',
                    },
                }
                ",
            ),
            (
                "project/urls.py",
                "
                from django.urls import include, path

                urlpatterns = [path('polls/', include('polls.urls'))]
                ",
            ),
            ("polls/__init__.py", ""),
            (
                "polls/apps.py",
                "
                from django.apps import AppConfig

                class PollsConfig(AppConfig):
                    name = 'polls'

                    def ready(self):
                        from . import signals
                ",
            ),
            (
                "polls/models.py",
                "
                from django.db import models
                from django.contrib.auth.models import User

                class Question(models.Model):
                    question_text = models.CharField(max_length=200)
                    author = models.ForeignKey(User, on_delete=models.CASCADE)

                class Choice(models.Model):
                    question = models.ForeignKey(Question, on_delete=models.CASCADE, related_name='choices')
                    votes = models.IntegerField(default=0)
                    replaces = models.OneToOneField('self', on_delete=models.CASCADE, null=True)
                    tags = models.ManyToManyField('Tag')

                class Tag(models.Model):
                    name = models.CharField(max_length=20)
                ",
            ),
            (
                "polls/admin.py",
                "
                from django.contrib import admin

                from .models import Choice, Question, Tag

                class ChoiceInline(admin.TabularInline):
                    model = Choice

                @admin.register(Question)
                class QuestionAdmin(admin.ModelAdmin):
                    inlines = [ChoiceInline]

                class OrphanAdmin(admin.ModelAdmin): ...

                admin.site.register(Tag)
                ",
            ),
            (
                "polls/views.py",
                "
                from django.shortcuts import render
                from django.views import generic

                class IndexView(generic.TemplateView):
                    template_name = 'polls/index.html'

                def vote(request, question_id):
                    return render(request, 'polls/detail.html', {})

                def unrouted(request):
                    return render(request, 'polls/index.html', {})
                ",
            ),
            (
                "polls/urls.py",
                "
                from django.urls import path

                from . import views

                urlpatterns = [
                    path('', views.IndexView.as_view()),
                    path('<int:question_id>/vote/', views.vote),
                    path('v/<int:question_id>/', views.vote),
                ]
                ",
            ),
            (
                "polls/forms.py",
                "
                from django import forms

                class QuestionForm(forms.ModelForm): ...

                class NotAForm: ...
                ",
            ),
            (
                "polls/signals.py",
                "
                from django.db.models.signals import post_save
                from django.dispatch import receiver

                from .models import Choice

                @receiver(post_save, sender=Choice)
                def count_vote(sender, instance, **kwargs): ...
                ",
            ),
            ("polls/management/__init__.py", ""),
            ("polls/management/commands/__init__.py", ""),
            (
                "polls/management/commands/close_poll.py",
                "
                from django.core.management.base import BaseCommand

                class Command(BaseCommand):
                    help = 'Closes the poll.'
                ",
            ),
            (
                "polls/management/commands/_private.py",
                "",
            ),
            ("polls/templates/polls/index.html", ""),
            ("polls/templates/polls/detail.html", ""),
        ];
        sources.extend_from_slice(extra);
        sources
    }

    /// where a symbol is, as `path:line`, the path below the project root or site-packages
    fn at(test: &TemplateTest, symbol: &StructureSymbol) -> String {
        let file = symbol.target.file();
        let line = LineIndex::from_source_text(&source_text(&test.db, file))
            .line_index(symbol.target.focus_range().start());
        let path = with_forward_slashes(file.path(&test.db).as_str());
        let path = path
            .strip_prefix("/src/")
            .or_else(|| path.strip_prefix("/site-packages/"))
            .unwrap_or(&path)
            .to_string();
        format!("{path}:{line}")
    }

    fn named(test: &TemplateTest, symbol: &StructureSymbol) -> String {
        format!("{} @ {}", symbol.name, at(test, symbol))
    }

    /// the structure as lines, indented by depth
    fn render(test: &TemplateTest, projects: &[DjangoProjectStructure]) -> Vec<String> {
        let mut lines = Vec::new();
        for project in projects {
            lines.push(format!("settings {}", named(test, &project.settings)));
            if let Some(urlconf) = &project.urlconf {
                lines.push(format!("urlconf {}", named(test, urlconf)));
            }
            if let Some(manage) = &project.manage {
                lines.push(format!("manage {}", named(test, manage)));
            }
            if !project.undecided.is_empty() {
                lines.push(format!("undecided {:?}", project.undecided));
            }
            for app in &project.apps {
                let mut line = format!("app {} ({})", app.label, app.name);
                if let Some(config) = &app.config {
                    let _ = write!(line, " config {}", named(test, config));
                }
                if app.external {
                    line.push_str(" external");
                }
                lines.push(line);
                for model in &app.models {
                    let mut line = format!("  model {}", named(test, &model.symbol));
                    // what can't be told is written with a question mark
                    for (flag, name) in [
                        (model.abstract_model, "abstract"),
                        (model.proxy, "proxy"),
                        (model.in_admin, "in admin"),
                    ] {
                        match flag {
                            Some(true) => {
                                let _ = write!(line, " {name}");
                            }
                            Some(false) => {}
                            None => {
                                let _ = write!(line, " {name}?");
                            }
                        }
                    }
                    for admin in &model.admins {
                        let _ = write!(line, " by {}", admin.name);
                    }
                    lines.push(line);
                    for field in &model.fields {
                        let mut line =
                            format!("    field {} {}", named(test, &field.symbol), field.kind);
                        if let Some(type_name) = &field.type_name {
                            let _ = write!(line, ": {type_name}");
                        }
                        if let Some(base) = &field.inherited_from {
                            let _ = write!(line, " from {base}");
                        }
                        if let Some(relation) = &field.relation {
                            let _ =
                                write!(line, " {} -> {}", relation.kind.as_str(), relation.target);
                            if let Some(target) = &relation.target_symbol {
                                let _ = write!(line, " @ {}", at(test, target));
                            }
                            if let Some(name) = &relation.related_name {
                                let _ = write!(line, " reverse {name}");
                            }
                        }
                        lines.push(line);
                    }
                }
                for admin in &app.admins {
                    let mut line =
                        format!("  admin {} {:?}", named(test, &admin.symbol), admin.models);
                    if admin.inline {
                        line.push_str(" inline");
                    }
                    match admin.registered {
                        Some(true) => line.push_str(" registered"),
                        Some(false) => line.push_str(" not registered"),
                        None => {}
                    }
                    lines.push(line);
                }
                for view in &app.views {
                    lines.push(format!(
                        "  view {} {} {:?} templates {:?}",
                        named(test, &view.symbol),
                        view.kind.as_str(),
                        view.routes,
                        view.templates.as_ref().map(|templates| templates
                            .iter()
                            .map(|template| named(test, template))
                            .collect::<Vec<_>>())
                    ));
                }
                for form in &app.forms {
                    lines.push(format!("  form {}", named(test, form)));
                }
                for serializer in &app.serializers {
                    lines.push(format!("  serializer {}", named(test, serializer)));
                }
                for receiver in &app.receivers {
                    lines.push(format!(
                        "  receiver {} {} from {:?}",
                        named(test, &receiver.symbol),
                        receiver.signal,
                        receiver.sender
                    ));
                }
                for command in &app.commands {
                    lines.push(format!("  command {}", named(test, command)));
                }
            }
            for command in &project.commands {
                lines.push(format!(
                    "command {} ({}) {:?}{}",
                    command.name,
                    command.app,
                    command.help,
                    command
                        .symbol
                        .as_ref()
                        .map(|symbol| format!(" {}", named(test, symbol)))
                        .unwrap_or_default()
                ));
            }
            for database in &project.databases {
                lines.push(format!(
                    "database {} {} name {:?} host {:?} port {:?} user {:?}{}",
                    database.alias,
                    database.engine,
                    database.name.as_deref().map(with_forward_slashes),
                    database.host,
                    database.port,
                    database.user,
                    database
                        .symbol
                        .as_ref()
                        .map(|symbol| format!(" @ {}", at(test, symbol)))
                        .unwrap_or_default()
                ));
            }
        }
        lines
    }

    fn structure(test: &TemplateTest) -> Vec<String> {
        render(test, &django_structure(&test.db))
    }

    #[test]
    fn a_project_is_its_installed_apps_in_order_with_what_django_makes_of_each() {
        let test = polls(&[]);
        assert_eq!(
            structure(&test),
            [
                "settings project.settings @ project/settings.py:1",
                "urlconf project.urls @ project/urls.py:1",
                "manage manage.py @ manage.py:1",
                "app admin (django.contrib.admin) config AdminConfig @ django/contrib/admin/apps.py:8 external",
                "app auth (django.contrib.auth) config AuthConfig @ django/contrib/auth/apps.py:4 external",
                "  model Group @ django/contrib/auth/models.py:5 in admin by GroupAdmin",
                "    field name @ django/contrib/auth/models.py:6 CharField",
                "  model User @ django/contrib/auth/models.py:8 in admin by UserAdmin",
                "    field password @ django/contrib/auth/base_user.py:5 CharField from auth.AbstractBaseUser",
                "    field username @ django/contrib/auth/models.py:9 CharField",
                "    field groups @ django/contrib/auth/models.py:10 ManyToManyField manyToMany -> auth.Group @ django/contrib/auth/models.py:5 reverse user_set",
                "  model AbstractBaseUser @ django/contrib/auth/base_user.py:4 abstract",
                "    field password @ django/contrib/auth/base_user.py:5 CharField",
                "app polls (polls) config PollsConfig @ polls/apps.py:4",
                "  model Question @ polls/models.py:5 in admin by QuestionAdmin",
                "    field question_text @ polls/models.py:6 CharField",
                "    field author @ polls/models.py:7 ForeignKey foreignKey -> auth.User @ django/contrib/auth/models.py:8 reverse question_set",
                "  model Choice @ polls/models.py:9",
                "    field question @ polls/models.py:10 ForeignKey foreignKey -> polls.Question @ polls/models.py:5 reverse choices",
                "    field votes @ polls/models.py:11 IntegerField",
                "    field replaces @ polls/models.py:12 OneToOneField oneToOne -> polls.Choice @ polls/models.py:9 reverse choice",
                "    field tags @ polls/models.py:13 ManyToManyField manyToMany -> polls.Tag @ polls/models.py:15 reverse choice_set",
                "  model Tag @ polls/models.py:15 in admin",
                "    field name @ polls/models.py:16 CharField",
                "  admin ChoiceInline @ polls/admin.py:6 [] inline",
                "  admin QuestionAdmin @ polls/admin.py:10 [\"polls.Question\"] registered",
                "  admin OrphanAdmin @ polls/admin.py:13 [] not registered",
                "  view IndexView @ polls/views.py:5 class [\"/polls/\"] templates Some([\"polls/index.html @ polls/templates/polls/index.html:1\"])",
                "  view vote @ polls/views.py:8 function [\"/polls/<int:question_id>/vote/\", \"/polls/v/<int:question_id>/\"] templates Some([\"polls/detail.html @ polls/templates/polls/detail.html:1\"])",
                "  form QuestionForm @ polls/forms.py:4",
                "  receiver count_vote @ polls/signals.py:8 post_save from Some(\"polls.Choice\")",
                "  command close_poll @ polls/management/commands/close_poll.py:1",
                "command check (django) Some(\"Checks the entire Django project for potential problems.\") Command @ django/core/management/commands/check.py:4",
                "command close_poll (polls) Some(\"Closes the poll.\") Command @ polls/management/commands/close_poll.py:4",
                "command createsuperuser (auth) Some(\"Used to create a superuser.\") Command @ django/contrib/auth/management/commands/createsuperuser.py:4",
                "command migrate (django) Some(\"Updates database schema.\") Command @ django/core/management/commands/migrate.py:4",
                "database default django.db.backends.sqlite3 name Some(\"/src/db.sqlite3\") host None port None user None @ project/settings.py:15",
                "database replica django.db.backends.postgresql name Some(\"polls\") host Some(\"db.example\") port None user Some(\"reader\") @ project/settings.py:19",
            ],
        );
    }

    #[test]
    fn an_edit_to_a_views_body_reads_no_model_again() {
        let mut test = TemplateTest::recording_with_site_packages(&polls_sources(&[]), DJANGO);
        let before = structure(&test);
        test.db.take_salsa_events();

        test.rewrite(
            "polls/views.py",
            "
            from django.shortcuts import render
            from django.views import generic

            class IndexView(generic.TemplateView):
                template_name = 'polls/index.html'

            def vote(request, question_id):
                answer = render(request, 'polls/detail.html', {})
                return answer

            def unrouted(request):
                return render(request, 'polls/index.html', {})
            ",
        );
        let after = structure(&test);
        let events = test.db.take_salsa_events();

        assert_eq!(before, after);
        let views = system_path_to_file(&test.db, "/src/polls/views.py").unwrap();
        let models = system_path_to_file(&test.db, "/src/polls/models.py").unwrap();
        assert_function_query_was_run(&test.db, super::facts::file_facts, views, &events);
        assert_function_query_was_not_run(&test.db, super::facts::file_facts, models, &events);
        for query in ["model_structure", "model_relations", "local_fields"] {
            assert_function_query_was_not_run_by_name(&test.db, query, None, &events);
        }
    }

    /// a project of `shop` alone, beside django's `auth`, with `settings` after `INSTALLED_APPS`
    fn shop(settings: &str, models: &str, admin: &str) -> TemplateTest {
        let settings = format!("INSTALLED_APPS = ['django.contrib.auth', 'shop']\n{settings}");
        TemplateTest::with_site_packages(
            &[
                MANAGE,
                ("project/__init__.py", ""),
                ("project/settings.py", &settings),
                ("shop/__init__.py", ""),
                ("shop/models.py", models),
                ("shop/admin.py", admin),
            ],
            DJANGO,
        )
    }

    /// the lines of the structure about `shop` that start with `prefix`, the indentation it gives
    /// them included
    fn lines(test: &TemplateTest, prefix: &str) -> Vec<String> {
        structure(test)
            .into_iter()
            .filter(|line| line.starts_with(prefix) && line.contains(" @ shop/"))
            .collect()
    }

    const ORDERS: &str = "
        from django.conf import settings
        from django.db import models

        class Customer(models.Model): ...

        class Order(models.Model):
            buyer = models.ForeignKey(settings.AUTH_USER_MODEL, on_delete=models.CASCADE)
        ";

    #[test]
    fn a_relation_to_a_setting_follows_djangos_default_where_the_settings_bind_none() {
        let test = shop("", ORDERS, "");
        assert_eq!(
            lines(&test, "    field"),
            [
                "    field buyer @ shop/models.py:8 ForeignKey foreignKey -> auth.User @ django/contrib/auth/models.py:8 reverse order_set"
            ]
        );
    }

    #[test]
    fn a_relation_to_a_setting_follows_the_settings_module_where_it_binds_one() {
        let test = shop("AUTH_USER_MODEL = 'shop.Customer'", ORDERS, "");
        assert_eq!(
            lines(&test, "    field"),
            [
                "    field buyer @ shop/models.py:8 ForeignKey foreignKey -> shop.Customer @ shop/models.py:5 reverse order_set"
            ]
        );
    }

    #[test]
    fn a_field_whose_target_cannot_be_read_is_listed_without_a_relation() {
        let test = shop(
            "",
            "
            import os

            from django.db import models

            class Order(models.Model):
                parent = models.ForeignKey(os.environ['TARGET'], on_delete=models.CASCADE)
            ",
            "",
        );
        assert_eq!(
            lines(&test, "    field"),
            ["    field parent @ shop/models.py:7 ForeignKey"]
        );
    }

    #[test]
    fn an_admin_is_not_called_unregistered_where_a_call_may_register_it() {
        let models = "
            from django.db import models

            class Order(models.Model): ...
            ";
        let admin = "
            from django.contrib import admin

            from .models import Order

            class OrderAdmin(admin.ModelAdmin): ...
            ";
        // the admin's autodiscovery is what runs the admin module
        let installed = |admin: &str| {
            project(
                "INSTALLED_APPS = ['django.contrib.admin', 'django.contrib.auth', 'shop']",
                &[
                    ("shop/__init__.py", ""),
                    ("shop/models.py", models),
                    ("shop/admin.py", admin),
                ],
                DJANGO,
            )
        };
        let unregistered = installed(admin);
        assert_eq!(
            lines(&unregistered, "  admin"),
            ["  admin OrderAdmin @ shop/admin.py:6 [] not registered"]
        );

        // `elsewhere` can't be resolved, so what its `register` does can't be told
        let unknown = installed(&format!(
            "{admin}
            from elsewhere import site

            site.register(Order, OrderAdmin)
            "
        ));
        assert_eq!(
            lines(&unknown, "  admin"),
            ["  admin OrderAdmin @ shop/admin.py:6 []"]
        );
    }

    #[test]
    fn a_model_only_the_admin_imports_is_registered_where_the_admin_discovers_it() {
        let models = "
            from django.db import models

            class Order(models.Model): ...
            ";
        let admin = "
            from django.contrib import admin

            from .extra import Refund

            admin.site.register(Refund)
            ";
        let extra = (
            "shop/extra.py",
            "
            from django.db import models

            class Refund(models.Model): ...
            ",
        );
        let models_of = |settings: &str| {
            let settings = format!("INSTALLED_APPS = [{settings}]\n");
            let test = TemplateTest::with_site_packages(
                &[
                    MANAGE,
                    ("project/__init__.py", ""),
                    ("project/settings.py", &settings),
                    ("shop/__init__.py", ""),
                    ("shop/models.py", models),
                    ("shop/admin.py", admin),
                    extra,
                ],
                DJANGO,
            );
            lines(&test, "  model")
        };

        assert_eq!(
            models_of("'django.contrib.admin', 'shop'"),
            [
                "  model Order @ shop/models.py:4",
                "  model Refund @ shop/extra.py:4 in admin"
            ]
        );
        // nothing imports the admin module without the admin installed
        assert_eq!(models_of("'shop'"), ["  model Order @ shop/models.py:4"]);
    }

    /// django's own sources, `overrides` written in place of the files of the same path
    fn django_with<'a>(overrides: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
        let mut sources: Vec<(&str, &str)> = DJANGO
            .iter()
            .filter(|(path, _)| !overrides.iter().any(|(replaced, _)| replaced == path))
            .copied()
            .collect();
        sources.extend_from_slice(overrides);
        sources
    }

    /// a project of `settings` and the files `files`, with django installed as `django`
    fn project(settings: &str, files: &[(&str, &str)], django: &[(&str, &str)]) -> TemplateTest {
        let mut sources = vec![
            MANAGE,
            ("project/__init__.py", ""),
            ("project/settings.py", settings),
        ];
        sources.extend_from_slice(files);
        TemplateTest::with_site_packages(&sources, django)
    }

    const SHOP_MODELS: (&str, &str) = (
        "shop/models.py",
        "
        from django.db import models

        class Order(models.Model): ...

        class Refund(models.Model): ...
        ",
    );

    #[test]
    fn a_module_django_never_imports_registers_nothing() {
        let test = project(
            "INSTALLED_APPS = ['django.contrib.admin', 'django.contrib.auth', 'shop']",
            &[
                ("shop/__init__.py", ""),
                SHOP_MODELS,
                (
                    "shop/admin.py",
                    "
                    from django.contrib import admin

                    from .models import Order

                    admin.site.register(Order)
                    ",
                ),
                (
                    "shop/unused.py",
                    "
                    from django.contrib import admin
                    from django.db.models.signals import post_save
                    from django.dispatch import receiver

                    from .models import Order, Refund

                    admin.site.register(Refund)

                    @receiver(post_save, sender=Order)
                    def on_save(sender, **kwargs): ...
                    ",
                ),
                (
                    "shop/tests.py",
                    "
                    from django.contrib.admin import AdminSite

                    from .models import Refund

                    site = AdminSite()
                    site.register(Refund)
                    ",
                ),
            ],
            DJANGO,
        );
        assert_eq!(
            lines(&test, "  "),
            [
                "  model Order @ shop/models.py:4 in admin",
                "  model Refund @ shop/models.py:6",
            ]
        );
    }

    #[test]
    fn a_registration_with_another_site_leaves_the_admin_alone() {
        let test = project(
            "INSTALLED_APPS = ['django.contrib.admin', 'django.contrib.auth', 'shop']",
            &[
                ("shop/__init__.py", ""),
                SHOP_MODELS,
                (
                    "shop/admin.py",
                    "
                    from django.contrib import admin
                    from django.contrib.admin.sites import AdminSite

                    from .models import Order, Refund

                    other = AdminSite()
                    other.register(Order)

                    @admin.register(Refund, site=other)
                    class RefundAdmin(admin.ModelAdmin): ...
                    ",
                ),
            ],
            DJANGO,
        );
        assert_eq!(
            lines(&test, "  "),
            [
                "  model Order @ shop/models.py:4",
                "  model Refund @ shop/models.py:6",
                "  admin RefundAdmin @ shop/admin.py:11 [] not registered",
            ]
        );
    }

    #[test]
    fn the_admin_without_its_autodiscovery_imports_no_admin_module() {
        let files = [
            ("shop/__init__.py", ""),
            SHOP_MODELS,
            (
                "shop/admin.py",
                "
                from django.contrib import admin

                from .models import Order

                admin.site.register(Order)
                ",
            ),
        ];
        let simple = project(
            "INSTALLED_APPS = ['django.contrib.admin.apps.SimpleAdminConfig', 'shop']",
            &files,
            DJANGO,
        );
        assert_eq!(
            lines(&simple, "  model"),
            [
                "  model Order @ shop/models.py:4",
                "  model Refund @ shop/models.py:6",
            ]
        );
        // the url tree calling `autodiscover()` itself imports them all the same
        let mut with_urls = files.to_vec();
        with_urls.push((
            "project/urls.py",
            "
            from django.contrib import admin

            admin.autodiscover()

            urlpatterns = []
            ",
        ));
        let discovered = project(
            "INSTALLED_APPS = ['django.contrib.admin.apps.SimpleAdminConfig', 'shop']\nROOT_URLCONF = 'project.urls'",
            &with_urls,
            &django_with(&[(
                "django/contrib/admin/__init__.py",
                "
                from django.contrib.admin.decorators import register
                from django.contrib.admin.options import ModelAdmin, StackedInline, TabularInline
                from django.contrib.admin.sites import site

                def autodiscover(): ...
                ",
            )]),
        );
        assert_eq!(
            lines(&discovered, "  model"),
            [
                "  model Order @ shop/models.py:4 in admin",
                "  model Refund @ shop/models.py:6",
            ]
        );
    }

    #[test]
    fn a_registration_and_a_receiver_are_read_through_an_alias() {
        let test = project(
            "INSTALLED_APPS = ['django.contrib.admin', 'django.contrib.auth', 'shop']",
            &[
                ("shop/__init__.py", ""),
                (
                    "shop/apps.py",
                    "
                    from django.apps import AppConfig

                    class ShopConfig(AppConfig):
                        name = 'shop'

                        def ready(self):
                            from . import hooks
                    ",
                ),
                SHOP_MODELS,
                (
                    "shop/aliases.py",
                    "
                    from django.contrib.admin import register as enlist
                    from django.dispatch import receiver as on
                    ",
                ),
                (
                    "shop/admin.py",
                    "
                    from django.contrib import admin

                    from .aliases import enlist
                    from .models import Order

                    @enlist(Order)
                    class OrderAdmin(admin.ModelAdmin): ...
                    ",
                ),
                (
                    "shop/hooks.py",
                    "
                    from django.db.models.signals import post_save

                    from .aliases import on
                    from .models import Refund

                    @on(post_save, sender=Refund)
                    def refunded(sender, **kwargs): ...
                    ",
                ),
            ],
            DJANGO,
        );
        assert_eq!(
            lines(&test, "  "),
            [
                "  model Order @ shop/models.py:4 in admin by OrderAdmin",
                "  model Refund @ shop/models.py:6",
                "  admin OrderAdmin @ shop/admin.py:8 [\"shop.Order\"] registered",
                "  receiver refunded @ shop/hooks.py:8 post_save from Some(\"shop.Refund\")",
            ]
        );
    }

    /// `admin.site` as django writes it: a `LazyObject` standing for the site class the admin's
    /// app config names
    const LAZY_SITE: &[(&str, &str)] = &[
        (
            "django/utils/functional.py",
            "
            class LazyObject:
                _wrapped = None

                def __getattr__(self, name):
                    return getattr(self._wrapped, name)
            ",
        ),
        (
            "django/contrib/admin/sites.py",
            "
            from django.utils.functional import LazyObject

            class AdminSite:
                def register(self, model_or_iterable, admin_class=None, **options): ...
                def unregister(self, model_or_iterable): ...
                def get_urls(self): ...

            class DefaultAdminSite(LazyObject):
                def _setup(self):
                    self._wrapped = AdminSite()

            site = DefaultAdminSite()
            ",
        ),
        (
            "django/contrib/admin/apps.py",
            "
            from django.apps import AppConfig

            class SimpleAdminConfig(AppConfig):
                default = False
                default_site = 'django.contrib.admin.sites.AdminSite'
                name = 'django.contrib.admin'

            class AdminConfig(SimpleAdminConfig):
                default = True
            ",
        ),
    ];

    #[test]
    fn a_registration_with_the_lazy_admin_site_is_read_through_the_site_class() {
        let test = project(
            "INSTALLED_APPS = ['django.contrib.admin', 'django.contrib.auth', 'shop']",
            &[
                ("shop/__init__.py", ""),
                SHOP_MODELS,
                (
                    "shop/admin.py",
                    "
                    from django.contrib import admin

                    from .models import Order

                    admin.site.register(Order)
                    admin.site.get_urls()
                    ",
                ),
            ],
            &django_with(LAZY_SITE),
        );
        assert_eq!(
            lines(&test, "  model"),
            [
                "  model Order @ shop/models.py:4 in admin",
                "  model Refund @ shop/models.py:6",
            ]
        );
    }

    #[test]
    fn a_registration_through_a_name_bound_to_the_method_is_read() {
        let files = [
            ("shop/__init__.py", ""),
            SHOP_MODELS,
            (
                "shop/registrar.py",
                "
                from django.contrib import admin

                add = admin.site.register
                ",
            ),
            (
                "shop/admin.py",
                "
                from django.contrib import admin

                from .models import Order
                from .registrar import add

                class OrderAdmin(admin.ModelAdmin): ...

                add(Order, OrderAdmin)
                ",
            ),
        ];
        let expected = [
            "  model Order @ shop/models.py:4 in admin by OrderAdmin",
            "  model Refund @ shop/models.py:6",
            "  admin OrderAdmin @ shop/admin.py:7 [\"shop.Order\"] registered",
        ];
        let settings = "INSTALLED_APPS = ['django.contrib.admin', 'django.contrib.auth', 'shop']";
        assert_eq!(lines(&project(settings, &files, DJANGO), "  "), expected);
        assert_eq!(
            lines(&project(settings, &files, &django_with(LAZY_SITE)), "  "),
            expected
        );
    }

    #[test]
    fn whether_a_model_is_in_the_admin_is_left_out_where_a_registration_cannot_be_read() {
        let test = project(
            "INSTALLED_APPS = ['django.contrib.admin', 'django.contrib.auth', 'shop']",
            &[
                ("shop/__init__.py", ""),
                SHOP_MODELS,
                (
                    "shop/admin.py",
                    "
                    from django.contrib import admin

                    from . import models

                    admin.site.register(models.Order)
                    admin.site.register(*[models.Refund])
                    ",
                ),
            ],
            DJANGO,
        );
        assert_eq!(
            lines(&test, "  model"),
            [
                "  model Order @ shop/models.py:4 in admin",
                "  model Refund @ shop/models.py:6 in admin?",
            ]
        );
    }

    #[test]
    fn the_settings_are_what_running_the_settings_module_makes_of_them() {
        let test = TemplateTest::with_site_packages(
            &[
                (
                    "manage.py",
                    "
                    import os

                    os.environ.setdefault('DJANGO_SETTINGS_MODULE', 'project.settings.local')
                    ",
                ),
                ("project/__init__.py", ""),
                ("project/settings/__init__.py", ""),
                (
                    "project/settings/base.py",
                    "
                    INSTALLED_APPS = ['django.contrib.auth']

                    DATABASES = {
                        'default': {'ENGINE': 'django.db.backends.postgresql', 'NAME': 'first', 'USER': 'one'},
                        'default': {'ENGINE': 'django.db.backends.postgresql', 'NAME': 'shop', 'USER': 'two'},
                    }
                    ",
                ),
                (
                    "project/settings/local.py",
                    "
                    from .base import *

                    INSTALLED_APPS += ['shop']
                    INSTALLED_APPS.append('blog')
                    INSTALLED_APPS.insert(0, 'django.contrib.admin')

                    DATABASES['default']['NAME'] = 'local'
                    DATABASES.update({'replica': {'ENGINE': 'django.db.backends.sqlite3', 'NAME': ':memory:'}})
                    ",
                ),
                ("shop/__init__.py", ""),
                SHOP_MODELS,
                ("blog/__init__.py", ""),
            ],
            DJANGO,
        );
        let structure = structure(&test);
        assert_eq!(
            structure
                .iter()
                .filter(|line| line.starts_with("app ")
                    || line.starts_with("database")
                    || line.starts_with("undecided"))
                .map(String::as_str)
                .collect::<Vec<_>>(),
            [
                "app admin (django.contrib.admin) config AdminConfig @ django/contrib/admin/apps.py:8 external",
                "app auth (django.contrib.auth) config AuthConfig @ django/contrib/auth/apps.py:4 external",
                "app shop (shop)",
                "app blog (blog)",
                "database default django.db.backends.postgresql name Some(\"local\") host None port None user Some(\"two\") @ project/settings/base.py:5",
                "database replica django.db.backends.sqlite3 name Some(\":memory:\") host None port None user None @ project/settings/local.py:9",
            ]
        );
    }

    #[test]
    fn a_setting_whose_value_cannot_be_told_is_undecided_and_not_read_short() {
        let undecided = |settings: &str| {
            let test = project(
                settings,
                &[
                    ("shop/__init__.py", ""),
                    SHOP_MODELS,
                    (
                        "shop/util.py",
                        "def extend(apps):\n    apps.append('blog')\n",
                    ),
                    ("blog/__init__.py", ""),
                ],
                DJANGO,
            );
            structure(&test)
                .into_iter()
                .filter(|line| line.starts_with("app ") || line.starts_with("undecided"))
                .collect::<Vec<_>>()
        };
        // a branch whose test can't be told may or may not add the app
        assert_eq!(
            undecided(
                "
                import os

                INSTALLED_APPS = ['shop']
                if os.environ.get('BLOG'):
                    INSTALLED_APPS += ['blog']
                "
            ),
            ["undecided [\"INSTALLED_APPS\"]", "app shop (shop)"]
        );
        // one that can be told is taken
        assert_eq!(
            undecided(
                "
                DEBUG = True

                INSTALLED_APPS = ['shop']
                if DEBUG:
                    INSTALLED_APPS += ['blog']
                "
            ),
            ["app shop (shop)", "app blog (blog)"]
        );
        // an entry that can't be read leaves the list undecided, with the entries that can
        assert_eq!(
            undecided(
                "
                import os

                INSTALLED_APPS = ['shop', os.environ.get('EXTRA_APP', 'blog')]
                "
            ),
            ["undecided [\"INSTALLED_APPS\"]", "app shop (shop)"]
        );
        // as does one naming a module that can't be found
        assert_eq!(
            undecided("INSTALLED_APPS = ['shop', 'missing']"),
            ["undecided [\"INSTALLED_APPS\"]", "app shop (shop)"]
        );
        // a conditional expression whose test can be told
        assert_eq!(
            undecided("INSTALLED_APPS = ['shop'] if True else ['blog']"),
            ["app shop (shop)"]
        );
        // a list handed to code that is not read may be changed by it
        assert_eq!(
            undecided(
                "
                from shop.util import extend

                INSTALLED_APPS = ['shop']
                extend(INSTALLED_APPS)
                "
            ),
            ["undecided [\"INSTALLED_APPS\"]"]
        );
    }

    #[test]
    fn a_model_whose_abstractness_cannot_be_told_says_so() {
        let test = shop(
            "",
            "
            import sys

            from django.db import models

            FLAG = len(sys.argv) > 1

            class Maybe(models.Model):
                x = models.IntegerField()

                class Meta:
                    abstract = FLAG
            ",
            "",
        );
        assert_eq!(
            lines(&test, "  model"),
            ["  model Maybe @ shop/models.py:8 abstract?"]
        );
    }

    #[test]
    fn a_symmetrical_many_to_many_to_its_own_model_has_no_reverse() {
        let test = shop(
            "",
            "
            from django.db import models

            class Person(models.Model):
                friends = models.ManyToManyField('self')
                pals = models.ManyToManyField('Person', symmetrical=True, related_name='palled')
                followers = models.ManyToManyField('self', symmetrical=False, related_name='following')
            ",
            "",
        );
        assert_eq!(
            lines(&test, "    field"),
            [
                "    field friends @ shop/models.py:5 ManyToManyField manyToMany -> shop.Person @ shop/models.py:4",
                "    field pals @ shop/models.py:6 ManyToManyField manyToMany -> shop.Person @ shop/models.py:4",
                "    field followers @ shop/models.py:7 ManyToManyField manyToMany -> shop.Person @ shop/models.py:4 reverse following",
            ]
        );
    }

    #[test]
    fn a_related_name_with_the_app_label_is_formatted_with_the_registry_s_label() {
        let test = TemplateTest::with_site_packages(
            &[
                MANAGE,
                ("project/__init__.py", ""),
                (
                    "project/settings.py",
                    "INSTALLED_APPS = ['django.contrib.auth', 'shop.apps.ShopConfig', 'board']",
                ),
                ("board/__init__.py", ""),
                ("shop/__init__.py", ""),
                (
                    "shop/apps.py",
                    "
                    from django.apps import AppConfig

                    class ShopConfig(AppConfig):
                        name = 'shop'
                        label = 'store'
                    ",
                ),
                (
                    "shop/models.py",
                    "
                    from django.db import models

                    class Node(models.Model):
                        parent = models.ForeignKey('self', on_delete=models.CASCADE, related_name='%(app_label)s_%(class)s_children')

                    class Pin(models.Model):
                        parent = models.ForeignKey('self', on_delete=models.CASCADE, related_name='%(app_label)s_pins')

                        class Meta:
                            app_label = 'board'
                    ",
                ),
            ],
            DJANGO,
        );
        assert_eq!(
            structure(&test)
                .into_iter()
                .filter(|line| line.starts_with("    field parent"))
                .collect::<Vec<_>>(),
            [
                "    field parent @ shop/models.py:5 ForeignKey foreignKey -> store.Node @ shop/models.py:4 reverse store_node_children",
                "    field parent @ shop/models.py:8 ForeignKey foreignKey -> board.Pin @ shop/models.py:7 reverse board_pins",
            ]
        );
    }

    #[test]
    fn a_related_name_a_constructor_hands_on_through_its_kwargs_names_the_accessor() {
        let test = shop(
            "",
            "
            from django.db import models

            class Person(models.Model):
                twin = models.OneToOneField('self', on_delete=models.CASCADE, related_name='mirror')
            ",
            "",
        );
        assert_eq!(
            lines(&test, "    field"),
            [
                "    field twin @ shop/models.py:5 OneToOneField oneToOne -> shop.Person @ shop/models.py:4 reverse mirror",
            ]
        );
    }

    /// django's `auth.User`, swappable as django declares it
    const SWAPPABLE_USER: &[(&str, &str)] = &[(
        "django/contrib/auth/models.py",
        "
        from django.db import models
        from django.contrib.auth.base_user import AbstractBaseUser

        class Group(models.Model):
            name = models.CharField(max_length=150)

        class User(AbstractBaseUser):
            username = models.CharField(max_length=150)

            class Meta:
                swappable = 'AUTH_USER_MODEL'
        ",
    )];

    #[test]
    fn a_swapped_out_model_is_not_listed() {
        let models_of = |settings: &str| {
            let test = project(
                settings,
                &[
                    ("shop/__init__.py", ""),
                    (
                        "shop/models.py",
                        "
                        from django.contrib.auth.base_user import AbstractBaseUser

                        class Customer(AbstractBaseUser): ...
                        ",
                    ),
                ],
                &django_with(SWAPPABLE_USER),
            );
            structure(&test)
                .into_iter()
                .filter(|line| line.starts_with("  model") || line.starts_with("undecided"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            models_of("INSTALLED_APPS = ['django.contrib.auth', 'shop']"),
            [
                "  model Group @ django/contrib/auth/models.py:5",
                "  model User @ django/contrib/auth/models.py:8",
                "  model AbstractBaseUser @ django/contrib/auth/base_user.py:4 abstract",
                "  model Customer @ shop/models.py:4",
            ]
        );
        assert_eq!(
            models_of(
                "INSTALLED_APPS = ['django.contrib.auth', 'shop']\nAUTH_USER_MODEL = 'shop.Customer'"
            ),
            [
                "  model Group @ django/contrib/auth/models.py:5",
                "  model AbstractBaseUser @ django/contrib/auth/base_user.py:4 abstract",
                "  model Customer @ shop/models.py:4",
            ]
        );
        assert_eq!(
            models_of(
                "import os\nINSTALLED_APPS = ['django.contrib.auth', 'shop']\nAUTH_USER_MODEL = os.environ['USER_MODEL']"
            ),
            [
                "undecided [\"AUTH_USER_MODEL\"]",
                "  model Group @ django/contrib/auth/models.py:5",
                "  model User @ django/contrib/auth/models.py:8",
                "  model AbstractBaseUser @ django/contrib/auth/base_user.py:4 abstract",
                "  model Customer @ shop/models.py:4",
            ]
        );
    }

    #[test]
    fn a_view_renders_the_template_its_route_or_its_own_method_names() {
        let test = project(
            "INSTALLED_APPS = ['shop']\nROOT_URLCONF = 'project.urls'",
            &[
                (
                    "project/urls.py",
                    "
                    from django.urls import path

                    from shop import views

                    urlpatterns = [
                        path('a/', views.PostView.as_view(template_name='shop/other.html')),
                        path('b/', views.PostView.as_view()),
                        path('c/', views.Overridden.as_view()),
                        path('d/', views.Computed.as_view()),
                    ]
                    ",
                ),
                ("shop/__init__.py", ""),
                (
                    "shop/views.py",
                    "
                    from django.views.generic import TemplateView

                    class PostView(TemplateView):
                        template_name = 'shop/post.html'

                    class Overridden(TemplateView):
                        template_name = 'shop/never.html'

                        def get_template_names(self):
                            return ['shop/real.html']

                    class Computed(TemplateView):
                        def get_template_names(self):
                            return [self.request.GET['template']]
                    ",
                ),
                ("shop/templates/shop/post.html", ""),
                ("shop/templates/shop/other.html", ""),
                ("shop/templates/shop/never.html", ""),
                ("shop/templates/shop/real.html", ""),
            ],
            DJANGO,
        );
        assert_eq!(
            lines(&test, "  view"),
            [
                "  view PostView @ shop/views.py:4 class [\"/a/\", \"/b/\"] templates Some([\"shop/other.html @ shop/templates/shop/other.html:1\", \"shop/post.html @ shop/templates/shop/post.html:1\"])",
                "  view Overridden @ shop/views.py:7 class [\"/c/\"] templates Some([\"shop/real.html @ shop/templates/shop/real.html:1\"])",
                "  view Computed @ shop/views.py:13 class [\"/d/\"] templates None",
            ]
        );
    }
}
