//! the registries django fills as it is set up: the installed apps a settings module names, the
//! modules django imports as it sets them up, and the models those modules make
//!
//! ```py
//! # mysite/settings.py
//! INSTALLED_APPS = ["django.contrib.auth", "polls"]
//! ```
//!
//! installs `auth` and `polls`, in that order. django imports each app's package and its `apps`
//! module, then each app's `models` module, then runs each app config's `ready`, and whatever
//! those import runs too. only those modules register anything with django, so only what they
//! make is a model django knows of. every part of it is read through what the code means rather
//! than how it is spelled: an app's label is its app config's, found as django finds it, and a
//! value the settings hold is what running the settings module makes of it
//!
//! what cannot be told is left out rather than guessed: an app whose config cannot be decided, a
//! model whose app label cannot be read. a setting whose value can't be told in full is named
//! `undecided`, so a list read from it is not taken for the whole of it

mod admin_uses;
pub mod facts;
pub mod setting_paths;
pub mod settings;
pub mod template_engines;

use compact_str::CompactString;
use ruff_db::files::File;
use ruff_python_ast::name::Name;
use ruff_text_size::TextRange;
use rustc_hash::{FxHashMap, FxHashSet};
use ty_module_resolver::{ImportingFile, Module, ModuleName, file_to_module, resolve_real_module};
use ty_python_core::definition::{Definition, DefinitionKind};

use crate::Db;
use crate::ResolvedDefinition;
use crate::declaration::declaration;
use crate::types::ide_support::{
    ClassAttributeValue, DjangoMetaString, class_attribute_function, class_attribute_value,
    class_creation_hands_over, class_definition_mro, django_model_structure, django_module_models,
    module_global_classes, module_global_definition,
};

use admin_uses::{AdminKey, AdminUse};
use facts::{
    ADMIN_MODULE, AdminArgument, Event, Method, ReceiverFact, Registration, Runs, Site, file_facts,
    function_facts,
};
use settings::{SettingRead, Value, module_settings};

/// the setting that lists the installed apps
pub(crate) const INSTALLED_APPS: &str = "INSTALLED_APPS";
/// the module holding django's default for every setting
pub(crate) const GLOBAL_SETTINGS: &str = "django.conf.global_settings";

/// the classes django gives a role to, by their qualified names
pub(crate) const MODEL: &str = "django.db.models.base.Model";
pub(crate) const APP_CONFIG: &str = "django.apps.config.AppConfig";
const ADMIN_CONFIG: &str = "django.contrib.admin.apps.AdminConfig";
/// the config of the admin app whose `ready` registers the admin's checks
const SIMPLE_ADMIN_CONFIG: &str = "django.contrib.admin.apps.SimpleAdminConfig";
/// the label of the app whose config names the class of `admin.site`, in `default_site`
const ADMIN_LABEL: &str = "admin";
const DEFAULT_SITE_ATTRIBUTE: &str = "default_site";
pub(crate) const MODEL_ADMIN: &str = "django.contrib.admin.options.ModelAdmin";

/// the method of an app config django calls once every app is registered
const READY: &str = "ready";
/// the package django's own modules are in, whose app configs' `ready` registers nothing with
/// the admin but the autodiscovery the admin's own runs
const DJANGO_PACKAGE: &str = "django";

/// the modules of an app django imports as it sets it up
pub(crate) const MODELS_MODULE: &str = "models";
const APPS_MODULE: &str = "apps";

/// what the settings module holds once it has run, with django's default for each setting it
/// leaves alone, and the name of each setting read whose value can't be told
pub struct Settings<'a, 'db> {
    pub db: &'db dyn Db,
    pub importing: ImportingFile<'db>,
    pub own: &'a settings::ModuleSettings,
    pub defaults: Option<&'a settings::ModuleSettings>,
    pub undecided: std::cell::RefCell<Vec<String>>,
}

impl<'a, 'db: 'a> Settings<'a, 'db> {
    pub fn new(db: &'db dyn Db, importing: ImportingFile<'db>, settings: File) -> Self {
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
    pub fn undecided(&self, name: &str) {
        let mut undecided = self.undecided.borrow_mut();
        if !undecided.iter().any(|known| known == name) {
            undecided.push(name.to_string());
        }
    }

    /// the value of the setting `name`: `None` where neither the settings module nor django's
    /// defaults bind it, and where it can't be told, which marks it undecided
    pub fn value(&self, name: &str) -> Option<&'a Value> {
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
    pub fn string(&self, name: &str) -> Option<String> {
        match self.value(name)? {
            Value::Str(text, _) => Some(text.to_string()),
            _ => {
                self.undecided(name);
                None
            }
        }
    }

    /// the apps `INSTALLED_APPS` installs, each resolved as django resolves its entry
    pub fn apps(&self) -> Vec<App<'db>> {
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
                Value::Str(entry, _) => App::resolve(self.db, self.importing, entry),
                _ => None,
            };
            match app {
                Some(app) => apps.push(app),
                None => self.undecided(INSTALLED_APPS),
            }
        }
        apps
    }

    /// the settings read whose value can't be told in full, by name
    pub fn into_undecided(self) -> Vec<String> {
        self.undecided.into_inner()
    }
}

/// an installed app, resolved as django's `AppConfig.create` resolves its entry
pub struct App<'db> {
    pub label: String,
    pub name: String,
    pub config: Option<Definition<'db>>,
    /// the app's package
    pub module: Option<Module<'db>>,
    /// the module the entry names, which django imports first: the package, or the module of
    /// the config class the entry names
    pub entry_module: Option<Module<'db>>,
    pub external: bool,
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
    pub fn contains(&self, module: &str) -> bool {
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
pub struct Model<'db> {
    pub definition: Definition<'db>,
    pub label: String,
    /// `app_label.ClassName`
    pub full_label: String,
}

/// the models django registers, by `app_label` and their name in lower case, as
/// `apps.get_model` finds the one a string names
pub struct ModelIndex<'a, 'db> {
    models: &'a [Model<'db>],
    by_label: FxHashMap<String, usize>,
}

impl<'a, 'db> ModelIndex<'a, 'db> {
    pub fn new(models: &'a [Model<'db>]) -> Self {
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
    pub fn lazy_target(&self, model: &Model<'db>, reference: &str) -> Option<&'a Model<'db>> {
        let full = if reference == "self" {
            model.full_label.clone()
        } else if reference.contains('.') {
            reference.to_string()
        } else {
            format!("{}.{reference}", model.label)
        };
        Some(&self.models[*self.by_label.get(&full.to_lowercase())?])
    }
}

/// what python runs as django is set up and its url tree imported
pub struct Setup {
    /// each module run whose running is read, in the order it first runs, with whether it
    /// certainly does
    pub modules: Vec<(File, Runs)>,
    /// each registration with an admin site, in the order they run
    pub registrations: Vec<(Registration, Runs)>,
    /// whether a call that may register with `admin.site` with any admin class runs
    pub may_register: bool,
    /// whether a call of what may be anything runs, which may register with `admin.site`, but
    /// with an admin class of the project's only one it is handed
    pub calls_unknown: bool,
    pub receivers: Vec<(ReceiverFact, Runs)>,
}

/// the installed apps of a settings module, as django has them once it has read them
pub struct InstalledApps<'a, 'db> {
    pub db: &'db dyn Db,
    /// the settings module
    pub settings: File,
    pub importing: ImportingFile<'db>,
    pub apps: &'a [App<'db>],
}

impl<'db> InstalledApps<'_, 'db> {
    /// the index of the app whose package holds `module`, the innermost where one app's package
    /// holds another's, as `apps.get_containing_app_config` decides it
    pub fn app_of_module(&self, module: &str) -> Option<usize> {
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

    pub fn full_label(&self, model: &ModelRef) -> Option<String> {
        Some(format!("{}.{}", self.model_label(model)?, model.name))
    }

    /// the class `admin.site` is an instance of: the one the admin app's config names in
    /// `default_site`, as django's `DefaultAdminSite` makes it
    pub fn default_site_class(&self) -> Option<Definition<'db>> {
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

    /// what python runs as django sets the project up, in the order it runs it: the settings
    /// module, each installed app's entry module and its `apps` module, then each app's `models`
    /// module, then what each app config's `ready` runs, the admin's autodiscovery among it, and
    /// last the url tree django imports for its first request
    pub fn setup(&self, urlconf: Option<File>) -> Setup {
        let db = self.db;
        let mut walk = Walk {
            structure: self,
            visited: FxHashMap::default(),
            setup: Setup {
                modules: Vec::new(),
                registrations: Vec::new(),
                may_register: false,
                calls_unknown: false,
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
    pub fn models(&self, setup: &Setup) -> Vec<Model<'db>> {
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
}

/// follows what running each module does, each module once, as python imports it once
struct Walk<'s, 'a, 'db> {
    structure: &'s InstalledApps<'a, 'db>,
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
                Event::CallsUnknown => self.setup.calls_unknown = true,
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
pub fn resolve_real(db: &dyn Db, importing: ImportingFile<'_>, name: &str) -> Option<File> {
    resolve_real_module(db, importing, &ModuleName::new(name)?)?.file(db)
}

pub fn module_name_of(db: &dyn Db, file: File) -> Option<String> {
    file_to_module(db, db.program_file(file).resolver_file(db))
        .map(|module| module.name(db).to_string())
}

pub fn is_stub(db: &dyn Db, file: File) -> bool {
    matches!(file.path(db).extension(), Some("pyi" | "byi"))
}

/// `module.Name` of what `definition` declares
pub fn qualified_name(db: &dyn Db, definition: Definition<'_>) -> Option<String> {
    declaration(db, &ResolvedDefinition::Definition(definition))?.qualified_name
}

/// whether `definition` is one of django's own, made by a module of the `django` package
pub fn is_djangos_own(db: &dyn Db, definition: Definition<'_>) -> bool {
    qualified_name(db, definition)
        .is_some_and(|name| name.split('.').next() == Some(DJANGO_PACKAGE))
}

/// whether `class` makes a class that is `base`, or inherits from it, by their qualified names
pub(crate) fn is_class_of(db: &dyn Db, class: Definition<'_>, base: &str) -> bool {
    if !matches!(class.kind(db), DefinitionKind::Class(_)) {
        return false;
    }
    qualified_name(db, class).as_deref() == Some(base)
        || mro_names(db, class).iter().any(|name| name == base)
}

/// `module.Class` of every class in `class`'s mro but itself
pub(crate) fn mro_names(db: &dyn Db, class: Definition<'_>) -> Vec<String> {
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
pub enum MetaLabel {
    Unset,
    Literal(CompactString),
    Unreadable,
}

/// a model, by what identifies it whether it is read from a stub or from the module the stub
/// describes: its module and class name, with the `Meta.app_label` that decides its app
#[derive(Debug, Clone, PartialEq, Eq, Hash, get_size2::GetSize)]
pub struct ModelRef {
    module: CompactString,
    name: CompactString,
    app_label: MetaLabel,
}

impl ModelRef {
    pub fn of(db: &dyn Db, model: Definition<'_>) -> Option<Self> {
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

    pub fn key(&self) -> CompactString {
        compact_str::format_compact!("{}.{}", self.module, self.name)
    }

    /// the class statement making the model, as its module binds it
    pub(crate) fn definition<'db>(
        &self,
        db: &'db dyn Db,
        importing: ImportingFile<'db>,
    ) -> Option<Definition<'db>> {
        let module = resolve_module_named(db, importing, &self.module)?;
        let class = module_global_definition(db, db.program_file(module.file(db)?), &self.name)?;
        matches!(class.kind(db), DefinitionKind::Class(_)).then_some(class)
    }
}

/// an admin class, by where it is declared
#[derive(Debug, Clone, PartialEq, Eq, Hash, get_size2::GetSize)]
pub struct AdminRef {
    pub file: File,
    pub name: CompactString,
    pub name_range: TextRange,
    pub full_range: TextRange,
}

/// the setting naming the urlconf module django starts its url tree at
const ROOT_URLCONF: &str = "ROOT_URLCONF";

/// what the checker knows of django's registries once `django.setup()` has run, for the
/// project whose settings module is `settings`
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct ProjectRegistry {
    /// whether every installed app is known. an app `INSTALLED_APPS` may hold beyond those read
    /// may declare relations to any model
    pub(crate) complete: bool,
    /// each module whose models django registers, in the order python first runs it, with
    /// whether it certainly runs as django is set up. a module that may or may not run, or that
    /// only the url tree imports, runs later if at all
    pub(crate) modules: Box<[(File, bool)]>,
    /// each installed app, by its package's dotted name and its label
    pub(crate) apps: Box<[(CompactString, CompactString)]>,
}

impl ProjectRegistry {
    /// a registry nothing is known of: where reading one starts
    fn unknown() -> Self {
        Self {
            complete: false,
            modules: Box::default(),
            apps: Box::default(),
        }
    }

    /// the label of the app whose package holds `module`, the innermost where one app's package
    /// holds another's, as `apps.get_containing_app_config` decides it
    pub(crate) fn label_of_module(&self, module: &str) -> Option<&str> {
        self.apps
            .iter()
            .filter(|(name, _)| {
                module
                    .strip_prefix(name.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
            })
            .max_by_key(|(name, _)| name.len())
            .map(|(_, label)| label.as_str())
    }
}

/// what django's registries hold once it is set up with the settings module `settings`
///
/// what python runs as django is set up is read through what the code means, and a module's
/// meaning may read a model's reverse accessors, which this answers: so a module the walk reads
/// may ask for this while it is being worked out. that fixpoint starts from knowing nothing
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| ProjectRegistry::unknown(),
    heap_size = ruff_memory_usage::heap_size,
)]
pub(crate) fn project_registry(db: &dyn Db, settings: File) -> ProjectRegistry {
    let importing =
        ImportingFile::File(settings, db.program_file(settings).resolver_environment(db));
    let values = Settings::new(db, importing, settings);
    let apps = values.apps();
    let urlconf = values
        .string(ROOT_URLCONF)
        .and_then(|name| resolve_real(db, importing, &name));
    let complete = !values
        .into_undecided()
        .iter()
        .any(|name| name == INSTALLED_APPS);
    let installed = InstalledApps {
        db,
        settings,
        importing,
        apps: &apps,
    };
    let set_up: FxHashSet<File> = installed
        .setup(None)
        .modules
        .into_iter()
        .filter(|(_, runs)| *runs == Runs::Certainly)
        .map(|(file, _)| file)
        .collect();
    let modules = installed
        .setup(urlconf)
        .modules
        .into_iter()
        .map(|(file, _)| (file, set_up.contains(&file)))
        .collect();
    ProjectRegistry {
        complete,
        modules,
        apps: apps
            .iter()
            .map(|app| (app.name.as_str().into(), app.label.as_str().into()))
            .collect(),
    }
}

/// the apps `INSTALLED_APPS` installs, as django reads them from the settings module, without
/// the modules django imports as it sets them up
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct InstalledAppLabels {
    /// whether every installed app is known
    complete: bool,
    /// each installed app, by its package's dotted name and its label
    apps: Box<[(CompactString, CompactString)]>,
}

impl InstalledAppLabels {
    /// the label of the app whose package holds `module`, the innermost where one app's package
    /// holds another's, as `apps.get_containing_app_config` decides it. `None` where not every
    /// installed app is known, since one that isn't may hold `module` more closely
    pub(crate) fn label_of_module(&self, module: &str) -> Option<&str> {
        if !self.complete {
            return None;
        }
        self.apps
            .iter()
            .filter(|(name, _)| {
                module
                    .strip_prefix(name.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
            })
            .max_by_key(|(name, _)| name.len())
            .map(|(_, label)| label.as_str())
    }

    /// whether an installed app is labelled `label`: `None` where none of those known is and not
    /// every one is known
    pub(crate) fn installs(&self, label: &str) -> Option<bool> {
        if self.app_labelled(label).is_some() {
            return Some(true);
        }
        self.complete.then_some(false)
    }

    /// the package of the app labelled `label`. django refuses two apps of one label, so where
    /// one is found it is the one, whatever the apps that aren't known are
    pub(crate) fn app_labelled(&self, label: &str) -> Option<&str> {
        self.apps
            .iter()
            .find(|(_, own)| own == label)
            .map(|(name, _)| name.as_str())
    }
}

/// the apps the settings module `settings` installs. it reads no module django imports as it is
/// set up, so what depends on it never waits on what those modules mean
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
pub(crate) fn installed_app_labels(db: &dyn Db, settings: File) -> InstalledAppLabels {
    let importing =
        ImportingFile::File(settings, db.program_file(settings).resolver_environment(db));
    let values = Settings::new(db, importing, settings);
    let apps: Box<[(CompactString, CompactString)]> = values
        .apps()
        .iter()
        .map(|app| (app.name.as_str().into(), app.label.as_str().into()))
        .collect();
    let complete = !values
        .into_undecided()
        .iter()
        .any(|name| name == INSTALLED_APPS);
    InstalledAppLabels { complete, apps }
}

/// what django's admin does with the registrations it is given, for the project whose settings
/// module is `settings`
#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct AdminSetup {
    /// whether the admin app is installed, whose config registers the admin's checks
    pub(crate) installed: bool,
    /// whether `admin.site.register` is django's own `AdminSite.register`, which adds what it is
    /// given to the registry the admin's checks read
    pub(crate) default_site_registers: bool,
}

/// [`AdminSetup`] of the project whose settings module is `settings`, read from its installed
/// apps alone
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| AdminSetup {
        installed: false,
        default_site_registers: false,
    },
    heap_size = ruff_memory_usage::heap_size,
)]
pub(crate) fn admin_setup(db: &dyn Db, settings: File) -> AdminSetup {
    let importing =
        ImportingFile::File(settings, db.program_file(settings).resolver_environment(db));
    let apps = Settings::new(db, importing, settings).apps();
    let installed = InstalledApps {
        db,
        settings,
        importing,
        apps: &apps,
    };
    AdminSetup {
        installed: apps.iter().any(|app| {
            app.config
                .is_some_and(|config| is_class_of(db, config, SIMPLE_ADMIN_CONFIG))
        }),
        default_site_registers: installed
            .default_site_class()
            .and_then(|class| class_attribute_function(db, class, facts::SITE_REGISTER_METHOD))
            .and_then(|register| qualified_name(db, register))
            .is_some_and(|register| register == facts::SITE_REGISTER),
    }
}

/// the models an instance of each admin class is made for, as the registrations that run as
/// django is set up and its url tree imported make them: `AdminSite.register` makes one instance
/// of the admin class it is given for each model it is given, on whichever site
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct AdminInstances {
    /// whether every registration that may run is read. one whose admin class may be any, a call
    /// that may register with any admin class, or a site whose `register` isn't django's may make
    /// an instance of any admin class for any model
    complete: bool,
    /// each admin class a registration names
    admins: Box<[RegisteredAdmin]>,
}

/// an admin class a registration names, with the models it is registered for: `None` where a
/// registration of it may not run, or names models that can't be read
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
struct RegisteredAdmin {
    admin: AdminRef,
    models: Option<Box<[ModelRef]>>,
}

impl AdminInstances {
    fn unknown() -> Self {
        Self {
            complete: false,
            admins: Box::default(),
        }
    }

    /// the models instances of the admin class declared at `name_range` of `file` are made for:
    /// `None` where they can't all be told, and empty where no registration names it
    pub(crate) fn models_of(&self, file: File, name_range: TextRange) -> Option<&[ModelRef]> {
        if !self.complete {
            return None;
        }
        match self.admins.iter().find(|registered| {
            registered.admin.file == file && registered.admin.name_range == name_range
        }) {
            Some(registered) => registered.models.as_deref(),
            None => Some(&[]),
        }
    }
}

/// [`AdminInstances`] of the project whose settings module is `settings`
///
/// which class a registration names is read through what the code means, which may read the
/// bases of an admin class, and those are read from this: that fixpoint starts from knowing
/// nothing
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| AdminInstances::unknown(),
    heap_size = ruff_memory_usage::heap_size,
)]
pub(crate) fn admin_instances(db: &dyn Db, settings: File) -> AdminInstances {
    let importing =
        ImportingFile::File(settings, db.program_file(settings).resolver_environment(db));
    let values = Settings::new(db, importing, settings);
    let apps = values.apps();
    let urlconf = values
        .string(ROOT_URLCONF)
        .and_then(|name| resolve_real(db, importing, &name));
    let installed = InstalledApps {
        db,
        settings,
        importing,
        apps: &apps,
    };
    let setup = installed.setup(urlconf);
    let mut complete = !setup.may_register;
    let default_site = std::cell::OnceCell::new();
    let default_site_method = |attribute: &str| {
        default_site
            .get_or_init(|| installed.default_site_class())
            .and_then(|class| class_attribute_function(db, class, attribute))
            .and_then(|method| qualified_name(db, method))
    };
    let mut admins: Vec<(AdminRef, Option<Vec<ModelRef>>)> = Vec::new();
    // the registrations read in full, by their calls
    let mut settled = FxHashSet::default();
    for (registration, runs) in &setup.registrations {
        let registers = match (&registration.method, registration.site) {
            (Method::Unregister, _) => continue,
            (Method::Register, Site::Default) => {
                default_site_method(facts::SITE_REGISTER_METHOD).as_deref()
                    == Some(facts::SITE_REGISTER)
            }
            (Method::Register, Site::Other | Site::Unknown) => true,
            (Method::OfDefaultSite(attribute), _) => match default_site_method(attribute) {
                Some(method) if method == facts::SITE_REGISTER => true,
                // another method of django's own site makes no instance
                Some(method) if method.split('.').next() == Some(DJANGO_PACKAGE) => continue,
                _ => false,
            },
        };
        // a method of a site of the project's own may make any instance
        if !registers {
            complete = false;
            continue;
        }
        let admin = match &registration.admin {
            AdminArgument::Default => continue,
            AdminArgument::Class(admin) => admin,
            // the registration makes an instance of one of them, for models it can't be told
            // which is made for
            AdminArgument::Unreadable { among: Some(among) } => {
                for admin in among {
                    match admins.iter_mut().find(|(known, _)| {
                        known.file == admin.file && known.name_range == admin.name_range
                    }) {
                        Some((_, models)) => *models = None,
                        None => admins.push((admin.clone(), None)),
                    }
                }
                continue;
            }
            AdminArgument::Unreadable { among: None } => {
                complete = false;
                continue;
            }
        };
        let models = match (runs, &registration.models) {
            (Runs::Certainly, Some(models)) => {
                settled.insert((registration.file, registration.range));
                Some(models)
            }
            _ => None,
        };
        let index = match admins
            .iter()
            .position(|(known, _)| known.file == admin.file && known.name_range == admin.name_range)
        {
            Some(index) => index,
            None => {
                admins.push((admin.clone(), Some(Vec::new())));
                admins.len() - 1
            }
        };
        let known = &mut admins[index].1;
        match (known.as_mut(), models) {
            (Some(known), Some(models)) => {
                for model in models {
                    if !known.contains(model) {
                        known.push(model.clone());
                    }
                }
            }
            _ => *known = None,
        }
    }
    unsolve_handed_over(db, &setup, &settled, &mut admins);
    AdminInstances {
        complete,
        admins: admins
            .into_iter()
            .map(|(admin, models)| RegisteredAdmin {
                admin,
                models: models.map(Vec::into_boxed_slice),
            })
            .collect(),
    }
}

/// leaves unsolved each admin class of `admins` that code python may run as django is set up
/// hands to something other than a registration read in full: that may register it for any
/// model. so may making the class, where that runs code of the project's or a library's, and an
/// admin class a library declares is handed to whatever its own code hands it to, which isn't read
fn unsolve_handed_over(
    db: &dyn Db,
    setup: &Setup,
    settled: &FxHashSet<(File, TextRange)>,
    admins: &mut [(AdminRef, Option<Vec<ModelRef>>)],
) {
    let is_project_file = |file: File| {
        !is_stub(db, file)
            && file_to_module(db, db.program_file(file).resolver_file(db))
                .and_then(|module| module.search_path(db))
                .is_some_and(ty_module_resolver::SearchPath::is_first_party)
    };
    for (admin, models) in admins.iter_mut() {
        if !is_project_file(admin.file) {
            *models = None;
        }
    }
    let solved: FxHashSet<AdminKey> = admins
        .iter()
        .filter(|(_, models)| models.as_ref().is_some_and(|models| !models.is_empty()))
        .map(|(admin, _)| (admin.file, admin.name_range))
        .collect();
    if solved.is_empty() {
        return;
    }
    // the modules of the project's own python runs as django is set up. a library's can't name
    // a class of the project's but through what the project hands it
    let files: Vec<File> = setup
        .modules
        .iter()
        .map(|(file, _)| *file)
        .filter(|file| is_project_file(*file))
        .collect();
    // every name a class may be bound to in them: its own, and each alias an import gives it
    let mut names: FxHashSet<Name> = admins
        .iter()
        .filter(|(admin, _)| solved.contains(&(admin.file, admin.name_range)))
        .map(|(admin, _)| Name::new(&admin.name))
        .collect();
    let aliases: Vec<(Name, Name)> = files
        .iter()
        .flat_map(|file| admin_uses::import_aliases(db, *file))
        .collect();
    loop {
        let before = names.len();
        for (name, alias) in &aliases {
            if names.contains(name) {
                names.insert(alias.clone());
            }
        }
        if names.len() == before {
            break;
        }
    }
    let mut handed_over = FxHashSet::default();
    let mut declared = FxHashMap::default();
    for file in files {
        let uses = admin_uses::admin_uses(db, file, &solved, &names);
        for (admin, used) in uses.uses {
            match used {
                AdminUse::Registration(range) if settled.contains(&(file, range)) => {}
                _ => {
                    handed_over.insert(admin);
                }
            }
        }
        declared.extend(uses.classes);
    }
    for (admin, models) in admins.iter_mut() {
        let key = (admin.file, admin.name_range);
        if !solved.contains(&key) {
            continue;
        }
        let made_alone = declared
            .get(&key)
            .is_some_and(|class| !class_creation_hands_over(db, *class));
        if handed_over.contains(&key) || !made_alone {
            *models = None;
        }
    }
}
